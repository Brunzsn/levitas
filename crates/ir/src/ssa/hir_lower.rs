//! HIR instruction lowering for SSA construction.
//!
//! Maps each normalized HIR instruction onto committed SSA `InstKind`s and
//! resolves operand/place/pattern ids against the builder's current state.

use super::build::{Builder, FlowCtx};
use super::hir_scan::hir_inst_name;
use super::*;
use crate::hir::{HirInst, HirInstKind};

impl<'a> Builder<'a> {
    pub(super) fn lower_inst(&mut self, inst: &HirInst, ctx: &FlowCtx<'a>) -> Result<(), BuildError> {
        if self.current.is_none() {
            return Ok(());
        }
        let expected = inst.kind.result_count();
        if inst.results.len() != expected {
            return Err(BuildError::ResultCountMismatch {
                op: hir_inst_name(&inst.kind),
                expected,
                found: inst.results.len(),
                line: inst.line,
            });
        }

        match &inst.kind {
            HirInstKind::Throw(value) => {
                let value = self.resolve_operand(*value);
                self.emit_throw(value, inst.line, ctx);
                Ok(())
            }
            HirInstKind::Raise { kind, message } => {
                if ctx.error_target.is_none() {
                    for slot in ctx.state_slots.iter().rev().copied() {
                        self.emit_clear_slot(slot, inst.line);
                    }
                }
                self.emit_inst(
                    InstKind::Raise {
                        kind: *kind,
                        message: *message,
                    },
                    Vec::new(),
                    inst.line,
                    ctx,
                );
                self.set_term(Terminator::Unreachable);
                Ok(())
            }
            HirInstKind::LoadUndefined(name) => {
                let result = self.map_result(inst.results[0])?;
                if ctx.error_target.is_none() {
                    for slot in ctx.state_slots.iter().rev().copied() {
                        self.emit_clear_slot(slot, inst.line);
                    }
                }
                self.emit_inst(InstKind::LoadUndefined(*name), vec![result], inst.line, ctx);
                self.set_term(Terminator::Unreachable);
                Ok(())
            }
            HirInstKind::Await(task) => {
                let task = self.resolve_operand(*task);
                self.lower_await(task, &inst.results, inst.line, ctx)
            }
            HirInstKind::Unary {
                op: UnaryOp::Await,
                value,
            } => {
                let task = self.resolve_operand(*value);
                self.lower_await(task, &inst.results, inst.line, ctx)
            }
            HirInstKind::ReadPlace(place) => {
                self.lower_read_place(place, &inst.results, inst.line, ctx)
            }
            HirInstKind::TestPattern { pattern, value } => {
                let pattern = self.resolve_pattern_id(*pattern)?;
                let value = self.resolve_operand(*value);
                let results = inst
                    .results
                    .iter()
                    .map(|&value| self.map_result(value))
                    .collect::<Result<Vec<_>, _>>()?;
                self.emit_inst(InstKind::TestPattern { pattern, value }, results, inst.line, ctx);
                Ok(())
            }
            HirInstKind::BindPattern { pattern, value } => {
                let pattern = self.resolve_pattern_id(*pattern)?;
                let value = self.resolve_operand(*value);
                self.emit_inst(InstKind::BindPattern { pattern, value }, Vec::new(), inst.line, ctx);
                Ok(())
            }
            other => {
                let kind = self
                    .convert_inst_kind(other)
                    .expect("special HIR operations handled above");
                let results = inst
                    .results
                    .iter()
                    .map(|&value| self.map_result(value))
                    .collect::<Result<Vec<_>, _>>()?;
                self.emit_inst(kind, results, inst.line, ctx);
                Ok(())
            }
        }
    }

    pub(super) fn lower_await(
        &mut self,
        task: Operand,
        results: &[ValueId],
        line: Line,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        let resume_param = self.map_result(results[0])?;
        let resume_block = self.new_block(vec![resume_param])?;
        self.set_term(Terminator::Await {
            task,
            resume: (resume_block, resume_param),
            error_edge: ctx.error_target,
            line,
        });
        self.current = Some(resume_block);
        Ok(())
    }

    pub(super) fn lower_read_place(
        &mut self,
        place: &Place,
        results: &[ValueId],
        line: Line,
        ctx: &FlowCtx<'a>,
    ) -> Result<(), BuildError> {
        let final_value = self.map_result(results[0])?;
        if place.segments.is_empty() {
            self.emit_inst(InstKind::LoadSlot(place.root), vec![final_value], line, ctx);
            return Ok(());
        }

        let first = self.fresh_value(ValueClass::Owned)?;
        self.emit_inst(InstKind::LoadSlot(place.root), vec![first], line, ctx);
        let mut current = first;
        let last_index = place.segments.len() - 1;
        for (index, segment) in place.segments.iter().enumerate() {
            let is_last = index == last_index;
            let out_value = if is_last {
                final_value
            } else {
                self.fresh_value(ValueClass::Owned)?
            };
            let kind = match segment {
                PlaceSegment::Index(operand) => InstKind::Index {
                    base: Operand::Value(current),
                    key: self.resolve_operand(*operand),
                },
                PlaceSegment::Attr(name) => InstKind::GetAttr {
                    base: Operand::Value(current),
                    attr: *name,
                    export: None,
                },
            };
            self.emit_inst(kind, vec![out_value], line, ctx);
            // The synthetic load/segment intermediate is released after the
            // next segment borrows it.
            self.emit_pure(InstKind::Drop(Operand::Value(current)), Vec::new(), line);
            if !is_last {
                current = out_value;
            }
        }
        Ok(())
    }

    pub(super) fn convert_inst_kind(&self, kind: &HirInstKind) -> Option<InstKind> {
        Some(match kind {
            HirInstKind::Const(id) => InstKind::Const(*id),
            HirInstKind::List(operands) => InstKind::MakeList(self.resolve_operands(operands)),
            HirInstKind::Map(pairs) => InstKind::MakeMap(
                pairs
                    .iter()
                    .map(|(key, value)| (self.resolve_operand(*key), self.resolve_operand(*value)))
                    .collect(),
            ),
            HirInstKind::MakeClosure(child) => InstKind::MakeClosure(*child),
            HirInstKind::LoadLocal(local) => InstKind::LoadSlot(SlotRef::Local(*local)),
            HirInstKind::StoreLocal { local, value } => InstKind::StoreSlot {
                slot: SlotRef::Local(*local),
                value: self.resolve_operand(*value),
            },
            HirInstKind::LoadCapture(capture) => InstKind::LoadSlot(SlotRef::Capture(*capture)),
            HirInstKind::LoadGlobal(global) => InstKind::LoadSlot(SlotRef::Global(*global)),
            HirInstKind::StoreGlobal { global, value } => InstKind::StoreSlot {
                slot: SlotRef::Global(*global),
                value: self.resolve_operand(*value),
            },
            HirInstKind::LoadImport { slot, name } => InstKind::LoadSlot(SlotRef::Import {
                slot: *slot,
                name: *name,
            }),
            HirInstKind::LoadName(name) => InstKind::LoadSlot(SlotRef::Name(*name)),
            HirInstKind::Unary { op, value } => InstKind::Unary {
                op: *op,
                value: self.resolve_operand(*value),
            },
            HirInstKind::Binary { op, lhs, rhs } => InstKind::Binary {
                op: *op,
                lhs: self.resolve_operand(*lhs),
                rhs: self.resolve_operand(*rhs),
            },
            HirInstKind::Truthy(value) => InstKind::Truthy(self.resolve_operand(*value)),
            HirInstKind::Index { base, key } => InstKind::Index {
                base: self.resolve_operand(*base),
                key: self.resolve_operand(*key),
            },
            HirInstKind::GetAttr { base, attr, export } => InstKind::GetAttr {
                base: self.resolve_operand(*base),
                attr: *attr,
                export: *export,
            },
            HirInstKind::Slice { base, bounds } => InstKind::Slice {
                base: self.resolve_operand(*base),
                bounds: SliceBounds {
                    start: bounds.start.map(|operand| self.resolve_operand(operand)),
                    stop: bounds.stop.map(|operand| self.resolve_operand(operand)),
                    step: bounds.step.map(|operand| self.resolve_operand(operand)),
                },
            },
            HirInstKind::Format(parts) => InstKind::Format(
                parts
                    .iter()
                    .map(|part| match part {
                        FormatPart::Text(text) => FormatPart::Text(text.clone()),
                        FormatPart::Value(operand) => {
                            FormatPart::Value(self.resolve_operand(*operand))
                        }
                    })
                    .collect(),
            ),
            HirInstKind::ParamBound(index) => InstKind::ParamBound(*index),
            HirInstKind::CheckConstructHead(head) => {
                InstKind::CheckConstructHead(self.resolve_operand(*head))
            }
            HirInstKind::PrepareConstructHead { head, name } => {
                InstKind::PrepareConstructHead {
                    head: self.resolve_operand(*head),
                    name: *name,
                }
            }
            HirInstKind::Construct { head, fields } => InstKind::Construct {
                head: match head {
                    ConstructHead::Value(value) => {
                        ConstructHead::Value(self.resolve_operand(*value))
                    }
                    ConstructHead::Dotted {
                        head,
                        variant_selected,
                        variant,
                    } => ConstructHead::Dotted {
                        head: self.resolve_operand(*head),
                        variant_selected: self.resolve_operand(*variant_selected),
                        variant: *variant,
                    },
                },
                fields: fields
                    .iter()
                    .map(|(name, value)| (*name, self.resolve_operand(*value)))
                    .collect(),
            },
            HirInstKind::Call {
                callee,
                args,
                kwargs,
            } => InstKind::Call {
                callee: self.resolve_operand(*callee),
                args: self.resolve_operands(args),
                kwargs: kwargs
                    .iter()
                    .map(|(name, value)| (*name, self.resolve_operand(*value)))
                    .collect(),
            },
            HirInstKind::MethodCall {
                receiver,
                method,
                method_id,
                method_flags,
                args,
                kwargs,
                export,
            } => InstKind::MethodCall {
                receiver: self.resolve_method_receiver(receiver),
                method: *method,
                method_id: *method_id,
                method_flags: *method_flags,
                args: self.resolve_operands(args),
                kwargs: kwargs
                    .iter()
                    .map(|(name, value)| (*name, self.resolve_operand(*value)))
                    .collect(),
                export: *export,
            },
            HirInstKind::Await(_) => return None,
            HirInstKind::AssignPlace { place, value, op } => InstKind::AssignPlace {
                place: self.resolve_place(place),
                value: self.resolve_operand(*value),
                op: *op,
            },
            HirInstKind::TestPattern { pattern, value } => InstKind::TestPattern {
                pattern: *pattern,
                value: self.resolve_operand(*value),
            },
            HirInstKind::BindPattern { pattern, value } => InstKind::BindPattern {
                pattern: *pattern,
                value: self.resolve_operand(*value),
            },
            HirInstKind::ResolveVariantHead {
                head,
                variant,
                fields,
            } => InstKind::ResolveVariantHead {
                head: self.resolve_operand(*head),
                variant: *variant,
                fields: fields.clone(),
            },
            HirInstKind::NoMatch(value) => InstKind::NoMatch(self.resolve_operand(*value)),
            HirInstKind::ValidateMapKey(value) => {
                InstKind::ValidateMapKey(self.resolve_operand(*value))
            }
            HirInstKind::ValidateEnumerate(value) => {
                InstKind::ValidateEnumerate(self.resolve_operand(*value))
            }
            HirInstKind::RangePrepare { start, stop, step } => InstKind::RangePrepare {
                start: self.resolve_operand(*start),
                stop: self.resolve_operand(*stop),
                step: step.map(|operand| self.resolve_operand(operand)),
            },
            HirInstKind::RangeNext { state } => {
                InstKind::RangeNext { state: self.resolve_operand(*state) }
            }
            HirInstKind::ReadPlace(_)
            | HirInstKind::Raise { .. }
            | HirInstKind::Throw(_)
            | HirInstKind::LoadUndefined(_) => return None,
        })
    }

    // ---- ownership/linear-value repair ------------------------------------

    pub(super) fn cleanup_inst(&self, value: ValueId) -> InstKind {
        if let Some(&local) = self.default_temp_slots.get(&value) {
            InstKind::StoreSlot {
                slot: SlotRef::Local(local),
                value: Operand::Value(value),
            }
        } else {
            InstKind::Drop(Operand::Value(value))
        }
    }
}
