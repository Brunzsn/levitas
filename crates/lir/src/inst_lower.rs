//! SSA instruction selection for lowering into LIR.
//!
//! Each committed SSA instruction lowers to core-ISA instructions plus
//! descriptor side-table entries, preserving source lines, ownership
//! transfers, and error edges.

use crate::*;
use crate::analysis::bitset_has;
use crate::error::LowerError;
use crate::lower::Lowerer;
use levitas_core::ops::{BinaryOp, UnaryOp};
use levitas_core::value::Value;
use levitas_ir::ssa::{Inst, InstKind};

impl Lowerer {
    pub(crate) fn lower_inst(
        &mut self,
        block_id: BlockId,
        inst_index: usize,
        inst: &Inst,
    ) -> Result<(), LowerError> {
        let line = inst.line;
        let first_result = |index: usize| -> Result<Register, LowerError> {
            let Some(&value) = inst.results.get(index) else {
                return Err(LowerError::UnsupportedOperation {
                    op: "missing SSA result",
                    line,
                });
            };
            self.reg(value)
        };

        match &inst.kind {
            InstKind::Const(id) => {
                let dst = first_result(0)?;
                self.push_inst(LirInst::new(
                    CoreOp::LoadConst,
                    LirOperand::Register(dst),
                    LirOperand::Const(*id),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::Clone(operand) => {
                let dst = first_result(0)?;
                match operand {
                    Operand::Const(id) => {
                        self.push_inst(LirInst::new(
                            CoreOp::LoadConst,
                            LirOperand::Register(dst),
                            LirOperand::Const(*id),
                            LirOperand::None,
                            None,
                            line,
                        ))?;
                    }
                    Operand::Value(source_value) => {
                        let source = self.reg(*source_value)?;
                        self.emit_clone_value(source, dst, line)?;
                    }
                }
            }
            InstKind::Drop(operand) => {
                self.emit_drop(*operand, line)?;
            }
            InstKind::ParamBound(_) => {
                // Verified in prepass: either used only as the block Branch
                // condition (lowered to JUMP_IF_BOUND) or completely unused.
                if let Some(&value) = inst.results.first() {
                    let info = self.plan.param_bounds.get(&value).ok_or(
                        LowerError::UnsupportedParamBoundUse {
                            value,
                            block: block_id,
                        },
                    )?;
                    if info.uses > 0 && !info.branch_condition {
                        return Err(LowerError::UnsupportedParamBoundUse {
                            value,
                            block: block_id,
                        });
                    }
                }
            }
            InstKind::LoadSlot(slot) => {
                let dst = first_result(0)?;
                match slot {
                    SlotRef::Local(local) => {
                        if local.index() >= self.plan.local_count as usize {
                            return Err(LowerError::LocalOutOfRange(*local));
                        }
                        // Hidden range-state locals are only SSA carriers for
                        // FOR_PREPARE/FOR_NEXT; their loop state lives in the
                        // frame loop-state block, never in the local slot.
                        if !self.plan.range_state_locals.contains_key(local) {
                            let forwardable =
                                bitset_has(&self.current_init_locals, local.0);
                            self.push_inst(LirInst::new(
                                CoreOp::LoadLocal,
                                LirOperand::Register(dst),
                                LirOperand::Local(*local),
                                LirOperand::None,
                                None,
                                line,
                            ))?;
                            if forwardable {
                                self.forwardable_loads.push(self.insts.len() - 1);
                            }
                        }
                    }
                    SlotRef::Capture(idx) => self.push_inst(LirInst::new(
                        CoreOp::LoadCapture,
                        LirOperand::Register(dst),
                        LirOperand::Capture(*idx),
                        LirOperand::None,
                        None,
                        line,
                    ))?,
                    SlotRef::Global(global) => self.push_inst(LirInst::new(
                        CoreOp::LoadGlobal,
                        LirOperand::Register(dst),
                        LirOperand::Global(*global),
                        LirOperand::None,
                        None,
                        line,
                    ))?,
                    SlotRef::Import { slot, name } => self.push_inst(LirInst::new(
                        CoreOp::LoadImport,
                        LirOperand::Register(dst),
                        LirOperand::ImportSlot(*slot),
                        LirOperand::Name(*name),
                        None,
                        line,
                    ))?,
                    SlotRef::Name(name) => self.push_inst(LirInst::new(
                        CoreOp::LoadName,
                        LirOperand::Register(dst),
                        LirOperand::Name(*name),
                        LirOperand::None,
                        None,
                        line,
                    ))?,
                }
            }
            InstKind::StoreSlot { slot, value } => match slot {
                SlotRef::Local(local) if self.plan.range_state_locals.contains_key(local) => {}
                SlotRef::Local(local) if self.plan.iter_loop_bases.contains_key(local) => {
                    let is_none = match value {
                        Operand::Const(id) => self
                            .function
                            .constants
                            .get(id.index())
                            .is_some_and(|constant| matches!(constant, Value::None)),
                        _ => false,
                    };
                    if !is_none {
                        return Err(LowerError::UnsupportedIterStateStore { slot: *local });
                    }
                    let base = self.plan.iter_loop_bases[local];
                    // Only base (host iterator value) and base+1 (snapshot of
                    // the iterated container) can hold an owned value;
                    // base+2/base+3 are always initialized to None by
                    // FOR_PREPARE and never written afterwards.
                    for offset in 0..2 {
                        self.push_inst(LirInst::new(
                            CoreOp::LoadNone,
                            LirOperand::Register(base + offset),
                            LirOperand::None,
                            LirOperand::None,
                            None,
                            line,
                        ))?;
                    }
                }
                SlotRef::Local(local) => {
                    self.emit_local_store(*local, *value, line)?;
                }
                SlotRef::Global(global) => {
                    let src = self.materialize_reg(*value, line)?;
                    self.push_inst(LirInst::new(
                        CoreOp::StoreGlobal,
                        LirOperand::Global(*global),
                        LirOperand::Register(src),
                        LirOperand::None,
                        None,
                        line,
                    ))?;
                }
                other => return Err(LowerError::UnsupportedStoreTarget { slot: *other }),
            },
            InstKind::Unary { op, value } => {
                let dst = first_result(0)?;
                let source = self.materialize_reg(*value, line)?;
                let core = match op {
                    UnaryOp::Neg => CoreOp::UnaryNeg,
                    UnaryOp::Not => CoreOp::UnaryNot,
                    UnaryOp::BitNot => CoreOp::UnaryBitNot,
                    UnaryOp::Await => {
                        return Err(LowerError::UnsupportedUnaryOp { op: *op, line });
                    }
                };
                self.push_inst(LirInst::new(
                    core,
                    LirOperand::Register(dst),
                    LirOperand::Register(source),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::Binary { op, lhs, rhs } => {
                let dst = first_result(0)?;
                // Constants ride directly in RK operand slots; no scratch
                // LOAD_CONST is emitted for binary operands.
                let lhs_operand = self.binary_operand(*lhs)?;
                let rhs_operand = self.binary_operand(*rhs)?;
                let core =
                    binary_core_op(*op).ok_or(LowerError::UnsupportedBinaryOp { op: *op, line })?;
                self.push_inst(LirInst::new(
                    core,
                    LirOperand::Register(dst),
                    lhs_operand,
                    rhs_operand,
                    None,
                    line,
                ))?;
            }
            InstKind::Truthy(value) => {
                let dst = first_result(0)?;
                let source = self.materialize_reg(*value, line)?;
                self.push_inst(LirInst::new(
                    CoreOp::Truthy,
                    LirOperand::Register(dst),
                    LirOperand::Register(source),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::Index { base, key } => {
                let dst = first_result(0)?;
                let base_reg = self.materialize_reg(*base, line)?;
                let key_value = self.value_operand(*key)?;
                let desc = self.add_index_desc(IndexDesc {
                    key: key_value,
                    consume_base: false,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::GetIndex,
                    LirOperand::Register(dst),
                    LirOperand::Register(base_reg),
                    LirOperand::IndexDesc(desc),
                    None,
                    line,
                ))?;
            }
            InstKind::GetAttr { base, attr, export } => {
                let dst = first_result(0)?;
                let base_reg = self.materialize_reg(*base, line)?;
                let desc = self.add_attr_desc(AttrDesc {
                    name: *attr,
                    export: *export,
                    consume_base: false,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::GetAttr,
                    LirOperand::Register(dst),
                    LirOperand::Register(base_reg),
                    LirOperand::AttrDesc(desc),
                    None,
                    line,
                ))?;
            }
            InstKind::Slice { base, bounds } => {
                let dst = first_result(0)?;
                let base_reg = self.materialize_reg(*base, line)?;
                let desc = self.add_slice_desc(SliceDesc {
                    start: match bounds.start {
                        Some(operand) => Some(self.value_operand(operand)?),
                        None => None,
                    },
                    stop: match bounds.stop {
                        Some(operand) => Some(self.value_operand(operand)?),
                        None => None,
                    },
                    step: match bounds.step {
                        Some(operand) => Some(self.value_operand(operand)?),
                        None => None,
                    },
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::Slice,
                    LirOperand::Register(dst),
                    LirOperand::Register(base_reg),
                    LirOperand::SliceDesc(desc),
                    None,
                    line,
                ))?;
            }
            InstKind::Format(parts) => {
                let dst = first_result(0)?;
                let mut desc_parts = Vec::with_capacity(parts.len());
                for part in parts {
                    match part {
                        FormatPart::Text(text) => {
                            desc_parts.push(FormatPartDesc::Text(text.clone()));
                        }
                        FormatPart::Value(operand) => {
                            desc_parts.push(FormatPartDesc::Value(self.value_operand(*operand)?));
                        }
                    }
                }
                let consume = vec![false; desc_parts.len()];
                let desc = self.add_format_desc(FormatDesc {
                    parts: desc_parts,
                    consume,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::Format,
                    LirOperand::Register(dst),
                    LirOperand::FormatDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::MakeList(elems) => {
                let dst = first_result(0)?;
                let mut items = Vec::with_capacity(elems.len());
                for elem in elems {
                    items.push(self.value_operand(*elem)?);
                }
                let desc = self.add_list_desc(ListDesc { items })?;
                self.push_inst(LirInst::new(
                    CoreOp::MakeList,
                    LirOperand::Register(dst),
                    LirOperand::ListDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::MakeMap(pairs) => {
                let dst = first_result(0)?;
                let mut entries = Vec::with_capacity(pairs.len());
                for (key, value) in pairs {
                    entries.push((self.value_operand(*key)?, self.value_operand(*value)?));
                }
                let desc = self.add_map_desc(MapDesc { entries })?;
                self.push_inst(LirInst::new(
                    CoreOp::MakeMap,
                    LirOperand::Register(dst),
                    LirOperand::MapDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::CheckConstructHead(head) => {
                let head_value = self.value_operand(*head)?;
                let desc =
                    self.add_construct_desc(ConstructDesc::CheckHead { head: head_value })?;
                self.push_inst(LirInst::new(
                    CoreOp::Construct,
                    LirOperand::None,
                    LirOperand::ConstructDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::PrepareConstructHead { head, name } => {
                let head_dst = first_result(0)?;
                let variant_selected = first_result(1)?;
                let head_value = self.value_operand(*head)?;
                let desc = self.add_construct_desc(ConstructDesc::PrepareHead {
                    head: head_value,
                    name: *name,
                    variant_selected,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::Construct,
                    LirOperand::Register(head_dst),
                    LirOperand::ConstructDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::Construct { head, fields } => {
                let dst = first_result(0)?;
                let head_desc = match head {
                    ConstructHead::Value(value) => {
                        ConstructHeadDesc::Value(self.value_operand(*value)?)
                    }
                    ConstructHead::Dotted {
                        head,
                        variant_selected,
                        variant,
                    } => ConstructHeadDesc::Dotted {
                        head: self.value_operand(*head)?,
                        variant_selected: self.value_operand(*variant_selected)?,
                        variant: *variant,
                    },
                };
                let mut field_values = Vec::with_capacity(fields.len());
                for (name, value) in fields {
                    field_values.push((*name, self.value_operand(*value)?));
                }
                let desc = self.add_construct_desc(ConstructDesc::Construct {
                    head: head_desc,
                    fields: field_values,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::Construct,
                    LirOperand::Register(dst),
                    LirOperand::ConstructDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::MakeClosure(child) => {
                let dst = first_result(0)?;
                self.push_inst(LirInst::new(
                    CoreOp::MakeClosure,
                    LirOperand::Register(dst),
                    LirOperand::Proto(*child),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::Call {
                callee,
                args,
                kwargs,
            } => {
                let dst = first_result(0)?;
                let callee_value = self.value_operand(*callee)?;
                let mut call_args = Vec::with_capacity(args.len());
                for arg in args {
                    call_args.push(self.value_operand(*arg)?);
                }
                let mut call_kwargs = Vec::with_capacity(kwargs.len());
                for (name, value) in kwargs {
                    call_kwargs.push((*name, self.value_operand(*value)?));
                }
                let desc = self.add_call_desc(CallDesc {
                    callee: callee_value,
                    args: call_args,
                    kwargs: call_kwargs,
                    discard: false,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::Call,
                    LirOperand::Register(dst),
                    LirOperand::CallDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::MethodCall {
                receiver,
                method,
                method_id,
                method_flags,
                args,
                kwargs,
                export,
            } => {
                let dst = first_result(0)?;
                let receiver_desc = match receiver {
                    MethodReceiver::Value(value) => {
                        MethodReceiverDesc::Value(self.value_operand(*value)?)
                    }
                    MethodReceiver::Place(place) => {
                        MethodReceiverDesc::Place(PlaceDesc::from_place(place, &self.plan.value_regs))
                    }
                };
                let mut call_args = Vec::with_capacity(args.len());
                for arg in args {
                    call_args.push(self.value_operand(*arg)?);
                }
                let mut call_kwargs = Vec::with_capacity(kwargs.len());
                for (name, value) in kwargs {
                    call_kwargs.push((*name, self.value_operand(*value)?));
                }
                let desc = self.add_method_desc(MethodDesc {
                    method: *method,
                    method_id: *method_id,
                    method_flags: *method_flags,
                    receiver: receiver_desc,
                    args: call_args,
                    kwargs: call_kwargs,
                    export: *export,
                    discard: false,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::MethodCall,
                    LirOperand::Register(dst),
                    LirOperand::MethodDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::AssignPlace { place, value, op } => {
                if op.is_none() && place.segments.is_empty() {
                    if let SlotRef::Local(local) = place.root {
                        self.emit_local_store(local, *value, line)?;
                        return Ok(());
                    }
                }
                let place_desc = PlaceDesc::from_place(place, &self.plan.value_regs);
                let value = self.value_operand(*value)?;
                let desc = self.add_assign_desc(AssignDesc {
                    place: place_desc,
                    value,
                    op: *op,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::AssignPlace,
                    LirOperand::AssignDesc(desc),
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::TestPattern { pattern, value } => {
                let dst = first_result(0)?;
                let value_reg = self.materialize_reg(*value, line)?;
                if pattern.index() >= self.plan.patterns.len() {
                    return Err(LowerError::PatternOutOfRange(*pattern));
                }
                self.push_inst(LirInst::new(
                    CoreOp::TestPattern,
                    LirOperand::PatternDesc(pattern.0),
                    LirOperand::Register(value_reg),
                    LirOperand::Register(dst),
                    None,
                    line,
                ))?;
            }
            InstKind::BindPattern { pattern, value } => {
                let value_reg = self.materialize_reg(*value, line)?;
                if pattern.index() >= self.plan.patterns.len() {
                    return Err(LowerError::PatternOutOfRange(*pattern));
                }
                self.push_inst(LirInst::new(
                    CoreOp::BindPattern,
                    LirOperand::PatternDesc(pattern.0),
                    LirOperand::Register(value_reg),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::ResolveVariantHead {
                head,
                variant,
                fields,
            } => {
                let head_reg = self.materialize_reg(*head, line)?;
                let desc = self.add_variant_head_desc(VariantHeadDesc {
                    variant: *variant,
                    fields: fields.clone(),
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::ResolveVariantHead,
                    LirOperand::Register(head_reg),
                    LirOperand::VariantHeadDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::NoMatch(value) => {
                let value_reg = self.materialize_reg(*value, line)?;
                self.push_inst(LirInst::new(
                    CoreOp::NoMatch,
                    LirOperand::Register(value_reg),
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::ValidateMapKey(value) => {
                let value_reg = self.materialize_reg(*value, line)?;
                self.push_inst(LirInst::new(
                    CoreOp::ValidateMapKey,
                    LirOperand::Register(value_reg),
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::ValidateEnumerate(value) => {
                let source = self.value_operand(*value)?;
                let desc = self.add_for_desc(ForDesc::ValidateEnumerate { source })?;
                self.push_inst(LirInst::new(
                    CoreOp::ForPrepare,
                    LirOperand::None,
                    LirOperand::ForDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::RangePrepare { start, stop, step } => {
                let _state_dst = first_result(0)?;
                let result_value = inst.results[0];
                let base = *self.plan.range_loop_bases.get(&result_value).ok_or(
                    LowerError::UnresolvedRangeLoop {
                        block: block_id,
                        value: result_value,
                    },
                )?;
                let start_value = self.value_operand(*start)?;
                let stop_value = self.value_operand(*stop)?;
                let step_value = match step {
                    Some(operand) => Some(self.value_operand(*operand)?),
                    None => None,
                };
                let desc = self.add_for_desc(ForDesc::PrepareRange {
                    start: start_value,
                    stop: stop_value,
                    step: step_value,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::ForPrepare,
                    LirOperand::Register(base),
                    LirOperand::ForDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::RangeNext { .. } => {
                if inst_index + 1 != self.block_inst_lens[block_id.index()] {
                    return Err(LowerError::UnsupportedIterationShape {
                        block: block_id,
                        reason: "RangeNext is not the block's final instruction",
                    });
                }
                let plan_index = *self.plan.block_next_plan.get(&block_id).ok_or(
                    LowerError::UnsupportedIterationShape {
                        block: block_id,
                        reason: "RangeNext is not followed by a Branch on has_next",
                    },
                )?;
                let plan = self.plan.next_plans[plan_index].clone();
                if !plan.range_next {
                    return Err(LowerError::UnsupportedIterationShape {
                        block: block_id,
                        reason: "RangeNext plan kind mismatch",
                    });
                }
                let desc = self.add_for_desc(ForDesc::RangeNext {
                    item: plan.item,
                    next_state: plan
                        .next_state
                        .ok_or(LowerError::UnsupportedIterationShape {
                            block: block_id,
                            reason: "RangeNext missing next_state register",
                        })?,
                    done: plan.done_label,
                    backedge_safepoint: false,
                    clear: None,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::ForNext,
                    LirOperand::Register(plan.base),
                    LirOperand::ForDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
                let _ = plan.next_state;
            }
            InstKind::IterPrepare { iter, slot } => {
                let base = *self.plan.iter_loop_bases
                    .get(slot)
                    .ok_or(LowerError::UnresolvedIterStateSlot { slot: *slot })?;
                match iter {
                    Operand::Const(id) => {
                        self.push_inst(LirInst::new(
                            CoreOp::LoadConst,
                            LirOperand::Register(base),
                            LirOperand::Const(*id),
                            LirOperand::None,
                            None,
                            line,
                        ))?;
                    }
                    Operand::Value(value) => {
                        let source = self.reg(*value)?;
                        let linear = self
                            .function
                            .value_class(*value)
                            .is_some_and(|class| class.is_linear());
                        if source < self.plan.local_count {
                            self.push_inst(LirInst::new(
                                CoreOp::LoadLocal,
                                LirOperand::Register(base),
                                LirOperand::Local(LocalId(source)),
                                LirOperand::None,
                                None,
                                line,
                            ))?;
                        } else if linear {
                            self.push_inst(LirInst::new(
                                CoreOp::MoveReg,
                                LirOperand::Register(base),
                                LirOperand::Register(source),
                                LirOperand::None,
                                None,
                                line,
                            ))?;
                        } else {
                            self.emit_clone_value(source, base, line)?;
                        }
                    }
                }
                let desc = self.add_for_desc(ForDesc::PrepareIter)?;
                self.push_inst(LirInst::new(
                    CoreOp::ForPrepare,
                    LirOperand::Register(base),
                    LirOperand::ForDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::IterNext { .. } => {
                if inst_index + 1 != self.block_inst_lens[block_id.index()] {
                    return Err(LowerError::UnsupportedIterationShape {
                        block: block_id,
                        reason: "IterNext is not the block's final instruction",
                    });
                }
                let plan_index = *self.plan.block_next_plan.get(&block_id).ok_or(
                    LowerError::UnsupportedIterationShape {
                        block: block_id,
                        reason: "IterNext is not followed by a Branch on has_next",
                    },
                )?;
                let plan = self.plan.next_plans[plan_index].clone();
                if plan.range_next {
                    return Err(LowerError::UnsupportedIterationShape {
                        block: block_id,
                        reason: "IterNext plan kind mismatch",
                    });
                }
                let desc = self.add_for_desc(ForDesc::IterNext {
                    item: plan.item,
                    done: plan.done_label,
                    backedge_safepoint: false,
                    clear: None,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::ForNext,
                    LirOperand::Register(plan.base),
                    LirOperand::ForDesc(desc),
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::Throw(value) => {
                let saved = self.temp_cursor;
                let reg = self.materialize_reg(*value, line)?;
                self.push_inst(LirInst::new(
                    CoreOp::Throw,
                    LirOperand::Register(reg),
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    line,
                ))?;
                self.temp_cursor = saved;
            }
            InstKind::Raise { kind, message } => {
                let desc = self.add_raise_desc(RaiseDesc {
                    kind: *kind,
                    message: *message,
                })?;
                self.push_inst(LirInst::new(
                    CoreOp::Raise,
                    LirOperand::RaiseDesc(desc),
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::LoadUndefined(name) => {
                self.push_inst(LirInst::new(
                    CoreOp::LoadUndefined,
                    LirOperand::Name(*name),
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    line,
                ))?;
            }
            InstKind::Guard(_) => {
                return Err(LowerError::UnsupportedOperation { op: "Guard", line });
            }
            InstKind::Safepoint => {
                // Handled by the block loop's pending-safepoint state.
                return Err(LowerError::UnsupportedSafepointPlacement {
                    block: block_id,
                    index: inst_index,
                });
            }
            InstKind::SafepointWaived => {
                // Handled by the block loop as a loop marker with no runtime
                // instruction.
                return Err(LowerError::UnsupportedOperation {
                    op: "SafepointWaived",
                    line,
                });
            }
            InstKind::CleanupPoint(id) => {
                let point = self
                    .function
                    .cleanups
                    .get(id.index())
                    .copied()
                    .ok_or(LowerError::CleanupOutOfRange(*id))?;
                let start =
                    u32::try_from(self.insts.len()).map_err(|_| LowerError::DescriptorOverflow)?;
                self.push_inst(LirInst::new(
                    CoreOp::ClearTemps,
                    LirOperand::Register(
                        u16::try_from(point.base).map_err(|_| LowerError::RegisterOverflow)?,
                    ),
                    LirOperand::Register(
                        u16::try_from(point.end).map_err(|_| LowerError::RegisterOverflow)?,
                    ),
                    LirOperand::None,
                    None,
                    line,
                ))?;
                self.pending_cleanup_start = Some((start, *id));
            }
            InstKind::ClearRange { base, end } => {
                let start =
                    u32::try_from(self.insts.len()).map_err(|_| LowerError::DescriptorOverflow)?;
                self.push_inst(LirInst::new(
                    CoreOp::ClearTemps,
                    LirOperand::Register(
                        u16::try_from(*base).map_err(|_| LowerError::RegisterOverflow)?,
                    ),
                    LirOperand::Register(
                        u16::try_from(*end).map_err(|_| LowerError::RegisterOverflow)?,
                    ),
                    LirOperand::None,
                    None,
                    line,
                ))?;
                let (range_start, cleanup) = match self.pending_cleanup_start.take() {
                    Some((start, id)) => (start, Some(id)),
                    None => (start, None),
                };
                self.inline_ranges.push(InlineCleanupRange {
                    start: range_start,
                    end: start + 1,
                    clear: Watermark::new(*base, *end),
                    result_register: None,
                    cleanup,
                });
            }
        }
        Ok(())
    }
}

fn binary_core_op(op: BinaryOp) -> Option<CoreOp> {
    Some(match op {
        BinaryOp::Add => CoreOp::Add,
        BinaryOp::Sub => CoreOp::Sub,
        BinaryOp::Mul => CoreOp::Mul,
        BinaryOp::Div => CoreOp::Div,
        BinaryOp::Rem => CoreOp::Rem,
        BinaryOp::Pow => CoreOp::Pow,
        BinaryOp::BitAnd => CoreOp::BitAnd,
        BinaryOp::BitOr => CoreOp::BitOr,
        BinaryOp::BitXor => CoreOp::BitXor,
        BinaryOp::Shl => CoreOp::Shl,
        BinaryOp::Shr => CoreOp::Shr,
        BinaryOp::Eq => CoreOp::Eq,
        BinaryOp::NotEq => CoreOp::NotEq,
        BinaryOp::Lt => CoreOp::Lt,
        BinaryOp::LtEq => CoreOp::LtEq,
        BinaryOp::Gt => CoreOp::Gt,
        BinaryOp::GtEq => CoreOp::GtEq,
        BinaryOp::In => CoreOp::In,
        BinaryOp::And | BinaryOp::Or => return None,
    })
}
