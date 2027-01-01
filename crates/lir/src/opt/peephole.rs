//! Post-lowering peephole optimization over LIR functions.
//!
//! This pass removes redundant local load/store round-trips, folds constant
//! loads and operation results into local registers, drops dead temporary
//! clears, and compacts jump targets/spans when instructions are removed. It
//! operates on an already assembled `LFunction`; the only inputs from lowering
//! are the source value classes and facts that are not represented in LIR.

use crate::*;
use crate::analysis::lower_const_is_scalar;
use crate::core_isa::{CoreOp, OperandKind, OperandRole, OperandSlot};
use levitas_core::value::Value;
use std::collections::{HashMap, HashSet, VecDeque};

mod control;
mod local_folding;
mod ops;
mod temp_coalescing;

/// Facts from the source SSA/lowering pass that guide peephole decisions but
/// are not part of the LIR model itself.
pub(crate) struct PeepholeFacts {
    pub value_classes: HashMap<ValueId, ValueClass>,
    pub captured_locals: Vec<LocalId>,
    pub scalar_locals: HashSet<Register>,
    pub forwardable_loads: Vec<usize>,
}

/// One instruction's read of a register, indexed for per-rule queries.
#[derive(Clone, Copy)]
struct UseSite {
    index: usize,
    direct: usize,
    descriptor: usize,
}

/// Pre-indexed register uses/writes/clears for one instruction stream state.
/// Rules that need to look up all uses of a candidate's temporary register
/// build this once per rule invocation instead of rescanning the whole
/// instruction stream per candidate.
struct UseIndex {
    reads: Vec<(Register, UseSite)>,
    writes: Vec<(Register, usize)>,
    clears: Vec<(Register, usize)>,
}

impl UseIndex {
    fn reads(&self, reg: Register) -> impl Iterator<Item = UseSite> + '_ {
        let start = self.reads.partition_point(|&(r, _)| r < reg);
        let end = self.reads.partition_point(|&(r, _)| r <= reg);
        self.reads[start..end].iter().map(|&(_, site)| site)
    }

    fn writes(&self, reg: Register) -> impl Iterator<Item = usize> + '_ {
        let start = self.writes.partition_point(|&(r, _)| r < reg);
        let end = self.writes.partition_point(|&(r, _)| r <= reg);
        self.writes[start..end].iter().map(|&(_, index)| index)
    }

    fn clears(&self, reg: Register) -> impl Iterator<Item = usize> + '_ {
        let start = self.clears.partition_point(|&(r, _)| r < reg);
        let end = self.clears.partition_point(|&(r, _)| r <= reg);
        self.clears[start..end].iter().map(|&(_, index)| index)
    }
}

/// Register ranges cleared implicitly on an exceptional control transfer:
/// handler waterlines clear from the waterline to the frame end, and active
/// inline cleanup ranges clear their watermark and optional result register.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EdgeClear {
    Range(Watermark),
    Register(Register),
}

/// One control-flow edge plus any implicit register clears performed before
/// control reaches the destination.
#[derive(Clone)]
struct CfgEdge {
    to: usize,
    clears: Vec<EdgeClear>,
}

/// Control-flow graph over the currently kept instructions, indexed by their
/// original positions. Edges follow fallthrough, branch targets, loop/iteration
/// metadata, finally dispatch targets, await resume/error targets, and
/// exception-table handler ranges. Peephole rules use this to reason about
/// paths that are not visible in linear instruction order.
struct InstGraph {
    succ: Vec<Vec<CfgEdge>>,
    pred: Vec<Vec<usize>>,
    entry: Option<usize>,
}

/// Optimize an assembled function in place. Labels, block spans, inline
/// ranges, and exception ranges are remapped to the compacted instruction
/// stream.
pub(crate) fn optimize(function: &mut LFunction, facts: &PeepholeFacts) {
    let labels = function
        .labels
        .iter()
        .map(|label| Some(label.target))
        .collect();
    let mut forwardable_loads = vec![false; function.insts.len()];
    for &index in &facts.forwardable_loads {
        if let Some(slot) = forwardable_loads.get_mut(index) {
            *slot = true;
        }
    }
    let mut pass = Peephole {
        function,
        facts,
        labels,
        forwardable_loads,
        len: 0,
        keep: Vec::new(),
        referenced_labels: HashSet::new(),
        scalar_regs: HashSet::new(),
        changed: false,
    };
    pass.peephole_optimize();
    for (label, target) in pass.function.labels.iter_mut().zip(pass.labels.iter()) {
        if let Some(target) = *target {
            label.target = target;
        }
    }
}

struct Peephole<'a> {
    function: &'a mut LFunction,
    facts: &'a PeepholeFacts,
    labels: Vec<Option<u32>>,
    forwardable_loads: Vec<bool>,
    len: usize,
    keep: Vec<bool>,
    referenced_labels: HashSet<LabelId>,
    scalar_regs: HashSet<Register>,
    changed: bool,
}

impl<'a> Peephole<'a> {
    fn inst_descriptor_use_count(&self, inst: &LirInst, reg: Register) -> usize {
        let mut count = 0usize;
        match inst.op {
            CoreOp::Call => {
                if let LirOperand::CallDesc(idx) = inst.b {
                    if let Some(desc) = self.function.calls.get(idx as usize) {
                        count += lir_value_uses_reg(desc.callee, reg);
                        for arg in &desc.args {
                            count += lir_value_uses_reg(*arg, reg);
                        }
                        for (_, value) in &desc.kwargs {
                            count += lir_value_uses_reg(*value, reg);
                        }
                    }
                }
            }
            CoreOp::MethodCall => {
                if let LirOperand::MethodDesc(idx) = inst.b {
                    if let Some(desc) = self.function.methods.get(idx as usize) {
                        match &desc.receiver {
                            MethodReceiverDesc::Value(v) => count += lir_value_uses_reg(*v, reg),
                            MethodReceiverDesc::Place(place) => {
                                count += place_desc_uses_reg(place, reg)
                            }
                        }
                        for arg in &desc.args {
                            count += lir_value_uses_reg(*arg, reg);
                        }
                        for (_, value) in &desc.kwargs {
                            count += lir_value_uses_reg(*value, reg);
                        }
                    }
                }
            }
            CoreOp::GetIndex => {
                if let LirOperand::IndexDesc(idx) = inst.c {
                    if let Some(desc) = self.function.index_descs.get(idx as usize) {
                        count += lir_value_uses_reg(desc.key, reg);
                    }
                }
            }
            CoreOp::Slice => {
                if let LirOperand::SliceDesc(idx) = inst.c {
                    if let Some(desc) = self.function.slice_descs.get(idx as usize) {
                        for value in [desc.start, desc.stop, desc.step].into_iter().flatten() {
                            count += lir_value_uses_reg(value, reg);
                        }
                    }
                }
            }
            CoreOp::Format => {
                if let LirOperand::FormatDesc(idx) = inst.b {
                    if let Some(desc) = self.function.format_descs.get(idx as usize) {
                        for part in &desc.parts {
                            if let FormatPartDesc::Value(value) = part {
                                count += lir_value_uses_reg(*value, reg);
                            }
                        }
                    }
                }
            }
            CoreOp::MakeList => {
                if let LirOperand::ListDesc(idx) = inst.b {
                    if let Some(desc) = self.function.list_descs.get(idx as usize) {
                        for item in &desc.items {
                            count += lir_value_uses_reg(*item, reg);
                        }
                    }
                }
            }
            CoreOp::MakeMap => {
                if let LirOperand::MapDesc(idx) = inst.b {
                    if let Some(desc) = self.function.map_descs.get(idx as usize) {
                        for (key, value) in &desc.entries {
                            count += lir_value_uses_reg(*key, reg);
                            count += lir_value_uses_reg(*value, reg);
                        }
                    }
                }
            }
            CoreOp::Construct => {
                if let LirOperand::ConstructDesc(idx) = inst.b {
                    if let Some(desc) = self.function.constructs.get(idx as usize) {
                        count += construct_desc_uses_reg(desc, reg);
                    }
                }
            }
            CoreOp::AssignPlace => {
                if let LirOperand::AssignDesc(idx) = inst.a {
                    if let Some(desc) = self.function.assigns.get(idx as usize) {
                        count += lir_value_uses_reg(desc.value, reg);
                        count += place_desc_uses_reg(&desc.place, reg);
                    }
                }
            }
            CoreOp::ForPrepare => {
                if let LirOperand::ForDesc(idx) = inst.b {
                    if let Some(desc) = self.function.for_descs.get(idx as usize) {
                        match desc {
                            ForDesc::PrepareRange { start, stop, step } => {
                                count += lir_value_uses_reg(*start, reg);
                                count += lir_value_uses_reg(*stop, reg);
                                if let Some(step) = step {
                                    count += lir_value_uses_reg(*step, reg);
                                }
                            }
                            ForDesc::ValidateEnumerate { source } => {
                                count += lir_value_uses_reg(*source, reg);
                            }
                            _ => {}
                        }
                    }
                }
            }
            CoreOp::TestPattern | CoreOp::BindPattern => {
                if let LirOperand::PatternDesc(idx) = inst.a {
                    if let Some(pattern) = self.function.patterns.get(idx as usize) {
                        count += pattern_desc_uses_reg(pattern, reg);
                    }
                }
            }
            _ => {}
        }
        count
    }

    fn visit_inst_direct_read_regs(
        &self,
        inst: &LirInst,
        visit: &mut impl FnMut(Register),
    ) {
        for desc in inst.op.meta().operands {
            if !matches!(desc.role, OperandRole::Read | OperandRole::ReadWrite) {
                continue;
            }
            let operand = match desc.slot {
                OperandSlot::A => inst.a,
                OperandSlot::B => inst.b,
                OperandSlot::C => inst.c,
                OperandSlot::Extra => continue,
            };
            if let LirOperand::Register(reg) = operand {
                visit(reg);
            }
        }
    }

    fn visit_inst_descriptor_read_regs(
        &self,
        inst: &LirInst,
        visit: &mut impl FnMut(Register),
    ) {
        match inst.op {
            CoreOp::Call => {
                if let LirOperand::CallDesc(idx) = inst.b {
                    if let Some(desc) = self.function.calls.get(idx as usize) {
                        visit_lir_value_read_reg(desc.callee, visit);
                        for arg in &desc.args {
                            visit_lir_value_read_reg(*arg, visit);
                        }
                        for (_, value) in &desc.kwargs {
                            visit_lir_value_read_reg(*value, visit);
                        }
                    }
                }
            }
            CoreOp::MethodCall => {
                if let LirOperand::MethodDesc(idx) = inst.b {
                    if let Some(desc) = self.function.methods.get(idx as usize) {
                        match &desc.receiver {
                            MethodReceiverDesc::Value(v) => visit_lir_value_read_reg(*v, visit),
                            MethodReceiverDesc::Place(place) => {
                                visit_place_read_regs(place, visit)
                            }
                        }
                        for arg in &desc.args {
                            visit_lir_value_read_reg(*arg, visit);
                        }
                        for (_, value) in &desc.kwargs {
                            visit_lir_value_read_reg(*value, visit);
                        }
                    }
                }
            }
            CoreOp::GetIndex => {
                if let LirOperand::IndexDesc(idx) = inst.c {
                    if let Some(desc) = self.function.index_descs.get(idx as usize) {
                        visit_lir_value_read_reg(desc.key, visit);
                    }
                }
            }
            CoreOp::Slice => {
                if let LirOperand::SliceDesc(idx) = inst.c {
                    if let Some(desc) = self.function.slice_descs.get(idx as usize) {
                        for value in [desc.start, desc.stop, desc.step].into_iter().flatten() {
                            visit_lir_value_read_reg(value, visit);
                        }
                    }
                }
            }
            CoreOp::Format => {
                if let LirOperand::FormatDesc(idx) = inst.b {
                    if let Some(desc) = self.function.format_descs.get(idx as usize) {
                        for part in &desc.parts {
                            if let FormatPartDesc::Value(value) = part {
                                visit_lir_value_read_reg(*value, visit);
                            }
                        }
                    }
                }
            }
            CoreOp::MakeList => {
                if let LirOperand::ListDesc(idx) = inst.b {
                    if let Some(desc) = self.function.list_descs.get(idx as usize) {
                        for item in &desc.items {
                            visit_lir_value_read_reg(*item, visit);
                        }
                    }
                }
            }
            CoreOp::MakeMap => {
                if let LirOperand::MapDesc(idx) = inst.b {
                    if let Some(desc) = self.function.map_descs.get(idx as usize) {
                        for (key, value) in &desc.entries {
                            visit_lir_value_read_reg(*key, visit);
                            visit_lir_value_read_reg(*value, visit);
                        }
                    }
                }
            }
            CoreOp::Construct => {
                if let LirOperand::ConstructDesc(idx) = inst.b {
                    if let Some(desc) = self.function.constructs.get(idx as usize) {
                        visit_construct_read_regs(desc, visit);
                    }
                }
            }
            CoreOp::AssignPlace => {
                if let LirOperand::AssignDesc(idx) = inst.a {
                    if let Some(desc) = self.function.assigns.get(idx as usize) {
                        visit_lir_value_read_reg(desc.value, visit);
                        visit_place_read_regs(&desc.place, visit);
                    }
                }
            }
            CoreOp::ForPrepare => {
                if let LirOperand::ForDesc(idx) = inst.b {
                    if let Some(desc) = self.function.for_descs.get(idx as usize) {
                        match desc {
                            ForDesc::PrepareRange { start, stop, step } => {
                                visit_lir_value_read_reg(*start, visit);
                                visit_lir_value_read_reg(*stop, visit);
                                if let Some(step) = step {
                                    visit_lir_value_read_reg(*step, visit);
                                }
                            }
                            ForDesc::ValidateEnumerate { source } => {
                                visit_lir_value_read_reg(*source, visit);
                            }
                            _ => {}
                        }
                    }
                }
            }
            CoreOp::TestPattern | CoreOp::BindPattern => {
                if let LirOperand::PatternDesc(idx) = inst.a {
                    if let Some(pattern) = self.function.patterns.get(idx as usize) {
                        visit_pattern_read_regs(pattern, visit);
                    }
                }
            }
            _ => {}
        }
    }

    fn visit_inst_write_regs(&self, inst: &LirInst, visit: &mut impl FnMut(Register)) {
        for desc in inst.op.meta().operands {
            if !matches!(desc.role, OperandRole::Write | OperandRole::ReadWrite) {
                continue;
            }
            if !matches!(desc.kind, OperandKind::Register | OperandKind::RegisterOrConst) {
                continue;
            }
            let operand = match desc.slot {
                OperandSlot::A => inst.a,
                OperandSlot::B => inst.b,
                OperandSlot::C => inst.c,
                OperandSlot::Extra => continue,
            };
            if let LirOperand::Register(reg) = operand {
                visit(reg);
            }
        }
        match inst.op {
            CoreOp::BindCaught => {
                if let LirOperand::BindingTargetDesc(idx) = inst.a {
                    if let Some(LirBindingTarget::Register(target)) =
                        self.function.binding_targets.get(idx as usize)
                    {
                        visit(*target);
                    }
                }
            }
            CoreOp::BindPattern | CoreOp::TestPattern => {
                if let LirOperand::PatternDesc(idx) = inst.a {
                    if let Some(pattern) = self.function.patterns.get(idx as usize) {
                        visit_pattern_write_regs(pattern, visit);
                    }
                }
            }
            CoreOp::Construct => {
                if let LirOperand::ConstructDesc(idx) = inst.b {
                    if let Some(ConstructDesc::PrepareHead {
                        variant_selected, ..
                    }) = self.function.constructs.get(idx as usize)
                    {
                        visit(*variant_selected);
                    }
                }
            }
            CoreOp::ClearTemps => {
                if let LirOperand::Register(base) = inst.a {
                    let end = match inst.b {
                        LirOperand::Register(end) if end != 0 => end,
                        _ => self.function.max_registers,
                    };
                    if base < end {
                        for reg in base..end {
                            visit(reg);
                        }
                    }
                }
            }
            CoreOp::ForPrepare | CoreOp::ForNext => {
                if let LirOperand::Register(base) = inst.a {
                    if let Some(limit) = base.checked_add(4) {
                        for reg in base..limit {
                            visit(reg);
                        }
                    }
                }
                if inst.op == CoreOp::ForNext {
                    if let LirOperand::ForDesc(idx) = inst.b {
                        match self.function.for_descs.get(idx as usize) {
                            Some(ForDesc::IterNext { item, clear, .. }) => {
                                visit(*item);
                                if let Some(watermark) = clear {
                                    self.visit_watermark_write_regs(*watermark, visit);
                                }
                            }
                            Some(ForDesc::RangeNext {
                                item,
                                next_state,
                                clear,
                                ..
                            }) => {
                                visit(*item);
                                visit(*next_state);
                                if let Some(watermark) = clear {
                                    self.visit_watermark_write_regs(*watermark, visit);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn visit_watermark_write_regs(
        &self,
        watermark: Watermark,
        visit: &mut impl FnMut(Register),
    ) {
        let max = self.function.max_registers as u32;
        let start = watermark.base.min(max) as Register;
        let end = if watermark.end == 0 {
            self.function.max_registers
        } else {
            watermark.end.min(max) as Register
        };
        if start < end {
            for reg in start..end {
                visit(reg);
            }
        }
    }

    fn build_use_index(&self) -> UseIndex {
        let mut index = UseIndex {
            reads: Vec::new(),
            writes: Vec::new(),
            clears: Vec::new(),
        };
        for i in 0..self.len {
            if !self.keep[i] {
                continue;
            }
            let inst = &self.function.insts[i];
            if inst.op == CoreOp::LoadNone {
                if let LirOperand::Register(reg) = inst.a {
                    index.clears.push((reg, i));
                }
            }
            let mut writes = Vec::new();
            self.visit_inst_write_regs(inst, &mut |reg| writes.push(reg));
            writes.sort_unstable();
            writes.dedup();
            for reg in writes {
                index.writes.push((reg, i));
            }
            let mut uses: Vec<(Register, usize, usize)> = Vec::new();
            let mut record = |reg: Register, descriptor: bool| {
                if let Some(entry) = uses.iter_mut().find(|(r, _, _)| *r == reg) {
                    if descriptor {
                        entry.2 += 1;
                    } else {
                        entry.1 += 1;
                    }
                } else if descriptor {
                    uses.push((reg, 0, 1));
                } else {
                    uses.push((reg, 1, 0));
                }
            };
            self.visit_inst_direct_read_regs(inst, &mut |reg| record(reg, false));
            self.visit_inst_descriptor_read_regs(inst, &mut |reg| record(reg, true));
            for (reg, direct, descriptor) in uses {
                index.reads.push((
                    reg,
                    UseSite {
                        index: i,
                        direct,
                        descriptor,
                    },
                ));
            }
        }
        index
            .reads
            .sort_unstable_by_key(|&(reg, site)| (reg, site.index));
        index
            .writes
            .sort_unstable_by_key(|&(reg, index)| (reg, index));
        index
            .clears
            .sort_unstable_by_key(|&(reg, index)| (reg, index));
        index
    }

    fn rewrite_inst_descriptor_uses(
        &mut self,
        inst: &LirInst,
        from: Register,
        to: Register,
    ) -> usize {
        let mut changed = 0usize;
        match inst.op {
            CoreOp::Call => {
                if let LirOperand::CallDesc(idx) = inst.b {
                    if let Some(desc) = self.function.calls.get_mut(idx as usize) {
                        changed += rewrite_lir_value(&mut desc.callee, from, to);
                        for arg in &mut desc.args {
                            changed += rewrite_lir_value(arg, from, to);
                        }
                        for (_, value) in &mut desc.kwargs {
                            changed += rewrite_lir_value(value, from, to);
                        }
                    }
                }
            }
            CoreOp::MethodCall => {
                if let LirOperand::MethodDesc(idx) = inst.b {
                    if let Some(desc) = self.function.methods.get_mut(idx as usize) {
                        match &mut desc.receiver {
                            MethodReceiverDesc::Value(v) => {
                                changed += rewrite_lir_value(v, from, to);
                            }
                            MethodReceiverDesc::Place(place) => {
                                changed += rewrite_place_desc(place, from, to);
                            }
                        }
                        for arg in &mut desc.args {
                            changed += rewrite_lir_value(arg, from, to);
                        }
                        for (_, value) in &mut desc.kwargs {
                            changed += rewrite_lir_value(value, from, to);
                        }
                    }
                }
            }
            CoreOp::GetIndex => {
                if let LirOperand::IndexDesc(idx) = inst.c {
                    if let Some(desc) = self.function.index_descs.get_mut(idx as usize) {
                        changed += rewrite_lir_value(&mut desc.key, from, to);
                    }
                }
            }
            CoreOp::Slice => {
                if let LirOperand::SliceDesc(idx) = inst.c {
                    if let Some(desc) = self.function.slice_descs.get_mut(idx as usize) {
                        for value in [&mut desc.start, &mut desc.stop, &mut desc.step] {
                            if let Some(value) = value {
                                changed += rewrite_lir_value(value, from, to);
                            }
                        }
                    }
                }
            }
            CoreOp::Format => {
                if let LirOperand::FormatDesc(idx) = inst.b {
                    if let Some(desc) = self.function.format_descs.get_mut(idx as usize) {
                        for part in &mut desc.parts {
                            if let FormatPartDesc::Value(value) = part {
                                changed += rewrite_lir_value(value, from, to);
                            }
                        }
                    }
                }
            }
            CoreOp::MakeList => {
                if let LirOperand::ListDesc(idx) = inst.b {
                    if let Some(desc) = self.function.list_descs.get_mut(idx as usize) {
                        for item in &mut desc.items {
                            changed += rewrite_lir_value(item, from, to);
                        }
                    }
                }
            }
            CoreOp::MakeMap => {
                if let LirOperand::MapDesc(idx) = inst.b {
                    if let Some(desc) = self.function.map_descs.get_mut(idx as usize) {
                        for (key, value) in &mut desc.entries {
                            changed += rewrite_lir_value(key, from, to);
                            changed += rewrite_lir_value(value, from, to);
                        }
                    }
                }
            }
            CoreOp::Construct => {
                if let LirOperand::ConstructDesc(idx) = inst.b {
                    if let Some(desc) = self.function.constructs.get_mut(idx as usize) {
                        changed += rewrite_construct_desc(desc, from, to);
                    }
                }
            }
            CoreOp::AssignPlace => {
                if let LirOperand::AssignDesc(idx) = inst.a {
                    if let Some(desc) = self.function.assigns.get_mut(idx as usize) {
                        changed += rewrite_lir_value(&mut desc.value, from, to);
                        changed += rewrite_place_desc(&mut desc.place, from, to);
                    }
                }
            }
            CoreOp::ForPrepare => {
                if let LirOperand::ForDesc(idx) = inst.b {
                    if let Some(desc) = self.function.for_descs.get_mut(idx as usize) {
                        match desc {
                            ForDesc::PrepareRange { start, stop, step } => {
                                changed += rewrite_lir_value(start, from, to);
                                changed += rewrite_lir_value(stop, from, to);
                                if let Some(step) = step {
                                    changed += rewrite_lir_value(step, from, to);
                                }
                            }
                            ForDesc::ValidateEnumerate { source } => {
                                changed += rewrite_lir_value(source, from, to);
                            }
                            _ => {}
                        }
                    }
                }
            }
            CoreOp::TestPattern | CoreOp::BindPattern => {
                if let LirOperand::PatternDesc(idx) = inst.a {
                    if let Some(pattern) = self.function.patterns.get_mut(idx as usize) {
                        changed += rewrite_pattern_desc(pattern, from, to);
                    }
                }
            }
            _ => {}
        }
        changed
    }

    fn inst_writes_reg(&self, inst: &LirInst, reg: Register) -> bool {
        for desc in inst.op.meta().operands {
            if !matches!(desc.role, OperandRole::Write | OperandRole::ReadWrite) {
                continue;
            }
            if !matches!(desc.kind, OperandKind::Register | OperandKind::RegisterOrConst) {
                continue;
            }
            let operand = match desc.slot {
                OperandSlot::A => inst.a,
                OperandSlot::B => inst.b,
                OperandSlot::C => inst.c,
                OperandSlot::Extra => continue,
            };
            if operand == LirOperand::Register(reg) {
                return true;
            }
        }
        match inst.op {
            CoreOp::BindCaught => {
                if let LirOperand::BindingTargetDesc(idx) = inst.a {
                    matches!(
                        self.function.binding_targets.get(idx as usize),
                        Some(LirBindingTarget::Register(target)) if *target == reg
                    )
                } else {
                    false
                }
            }
            CoreOp::BindPattern | CoreOp::TestPattern => {
                if let LirOperand::PatternDesc(idx) = inst.a {
                    self.function.patterns
                        .get(idx as usize)
                        .is_some_and(|pattern| pattern_binds_register(pattern, reg))
                } else {
                    false
                }
            }
            CoreOp::Construct => {
                if let LirOperand::ConstructDesc(idx) = inst.b {
                    matches!(
                        self.function.constructs.get(idx as usize),
                        Some(ConstructDesc::PrepareHead { variant_selected, .. })
                            if *variant_selected == reg
                    )
                } else {
                    false
                }
            }
            CoreOp::ClearTemps => {
                if let LirOperand::Register(base) = inst.a {
                    let end = match inst.b {
                        LirOperand::Register(end) if end != 0 => end,
                        _ => self.function.max_registers,
                    };
                    base <= reg && reg < end
                } else {
                    false
                }
            }
            CoreOp::ForPrepare | CoreOp::ForNext => {
                let mut hit = if let LirOperand::Register(base) = inst.a {
                    let base = base as u32;
                    base <= reg as u32 && (reg as u32) < base + 4
                } else {
                    false
                };
                if inst.op == CoreOp::ForNext {
                    if let LirOperand::ForDesc(idx) = inst.b {
                        if let Some(desc) = self.function.for_descs.get(idx as usize) {
                            match desc {
                                ForDesc::IterNext { item, clear, .. } => {
                                    hit |= *item == reg;
                                    if let Some(watermark) = clear {
                                        hit |= self.watermark_clobbers_register(*watermark, reg);
                                    }
                                }
                                ForDesc::RangeNext {
                                    item,
                                    next_state,
                                    clear,
                                    ..
                                } => {
                                    hit |= *item == reg || *next_state == reg;
                                    if let Some(watermark) = clear {
                                        hit |= self.watermark_clobbers_register(*watermark, reg);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                hit
            }
            _ => false,
        }
    }

    fn inst_clobbers_local(&self, inst: &LirInst, local: u16) -> bool {
        if self.inst_writes_reg(inst, local) {
            return true;
        }
        match inst.op {
            CoreOp::StoreLocal => inst.a == LirOperand::Local(LocalId(local)),
            CoreOp::AssignPlace => {
                if let LirOperand::AssignDesc(idx) = inst.a {
                    self.function.assigns.get(idx as usize).is_some_and(|desc| {
                        matches!(desc.place.root, LirSlotRef::Local(l) if l.0 == local)
                    })
                } else {
                    false
                }
            }
            CoreOp::MethodCall => {
                if let LirOperand::MethodDesc(idx) = inst.b {
                    self.function.methods.get(idx as usize).is_some_and(|desc| {
                        matches!(&desc.receiver, MethodReceiverDesc::Place(place)
                            if matches!(place.root, LirSlotRef::Local(l) if l.0 == local))
                    })
                } else {
                    false
                }
            }
            CoreOp::GetIndex | CoreOp::GetAttr => {
                if inst.b != LirOperand::Register(local) {
                    false
                } else {
                    match (inst.op, inst.c) {
                        (CoreOp::GetIndex, LirOperand::IndexDesc(idx)) => self
                            .function
                            .index_descs
                            .get(idx as usize)
                            .is_some_and(|desc| desc.consume_base),
                        (CoreOp::GetAttr, LirOperand::AttrDesc(idx)) => self
                            .function
                            .attr_descs
                            .get(idx as usize)
                            .is_some_and(|desc| desc.consume_base),
                        _ => false,
                    }
                }
            }
            CoreOp::MoveReg | CoreOp::StoreGlobal => {
                inst.b == LirOperand::Register(local)
            }
            _ => false,
        }
    }

    fn watermark_clobbers_register(&self, watermark: Watermark, reg: Register) -> bool {
        let end = if watermark.end == 0 {
            self.function.max_registers as u32
        } else {
            watermark.end
        };
        watermark.base <= reg as u32 && (reg as u32) < end
    }

    /// True when no kept instruction writes `local` and no implicit
    /// exception-transfer cleanup (handler waterline, inline range clear or
    /// result register, await error handler waterline) can clear it.
    fn local_is_globally_clobber_free(&self, local: u16) -> bool {
        for (idx, &keep) in self.keep.iter().enumerate() {
            if keep && self.inst_clobbers_local(&self.function.insts[idx], local) {
                return false;
            }
        }
        for range in &self.function.inline_ranges {
            if self.watermark_clobbers_register(range.clear, local)
                || range.result_register == Some(local)
            {
                return false;
            }
        }
        for handler in &self.function.exception_table {
            if self.watermark_clobbers_register(
                Watermark {
                    base: handler.waterline as u32,
                    end: 0,
                },
                local,
            ) {
                return false;
            }
        }
        for meta in &self.function.awaits {
            let Some(handler) = meta.error_handler else {
                continue;
            };
            if let Some(try_id) = meta.error_try_id {
                if self
                    .function
                    .try_states
                    .get(try_id.index())
                    .is_some_and(|state| {
                        self.watermark_clobbers_register(
                            Watermark {
                                base: state.waterline as u32,
                                end: 0,
                            },
                            local,
                        )
                    })
                {
                    return false;
                }
            }
            if self.function.try_states.iter().any(|state| {
                state.handler == handler
                    && self.watermark_clobbers_register(
                        Watermark {
                            base: state.waterline as u32,
                            end: 0,
                        },
                        local,
                    )
            }) {
                return false;
            }
        }
        true
    }

    fn edge_clear_clobbers_local(&self, clear: EdgeClear, local: u16) -> bool {
        match clear {
            EdgeClear::Range(watermark) => self.watermark_clobbers_register(watermark, local),
            EdgeClear::Register(register) => register == local,
        }
    }

    /// Resolve a label to the first kept instruction at or after its target.
    fn label_position(&self, label: LabelId) -> Option<usize> {
        let target = self.labels.get(label.index()).copied().flatten()? as usize;
        next_kept_at_or_after(&self.keep, target).filter(|&position| position < self.len)
    }

    fn build_control_flow_graph(&self) -> InstGraph {
        let n = self.len;
        let mut succ: Vec<Vec<CfgEdge>> = vec![Vec::new(); n];
        // Inline cleanup ranges clear on error propagation from any protected
        // instruction in the range, before dispatch to a handler.
        let mut inline_clears: Vec<Vec<EdgeClear>> = vec![Vec::new(); n];
        for range in &self.function.inline_ranges {
            let start = (range.start as usize).min(n);
            let end = (range.end as usize).min(n);
            if start >= end {
                continue;
            }
            let mut clears = vec![EdgeClear::Range(range.clear)];
            if let Some(register) = range.result_register {
                clears.push(EdgeClear::Register(register));
            }
            for idx in start..end {
                for &clear in &clears {
                    if !inline_clears[idx].contains(&clear) {
                        inline_clears[idx].push(clear);
                    }
                }
            }
        }
        for idx in 0..n {
            if !self.keep[idx] {
                continue;
            }
            let inst = &self.function.insts[idx];
            if let Some(label) = inst.target {
                if let Some(to) = self.label_position(label) {
                    add_cfg_edge(&mut succ, idx, to);
                }
            }
            let falls_through = !matches!(
                inst.op,
                CoreOp::Jump
                    | CoreOp::LoopJump
                    | CoreOp::Return
                    | CoreOp::ReturnNone
                    | CoreOp::Throw
                    | CoreOp::Raise
                    | CoreOp::NoMatch
                    | CoreOp::FlowBreak
                    | CoreOp::FlowContinue
                    | CoreOp::FlowReturn
                    | CoreOp::DispatchFinally
            );
            if falls_through {
                if let Some(next) = next_kept_at_or_after(&self.keep, idx + 1) {
                    add_cfg_edge(&mut succ, idx, next);
                }
            }
            match inst.op {
                CoreOp::ForNext => {
                    if let LirOperand::ForDesc(desc_idx) = inst.b {
                        if let Some(desc) = self.function.for_descs.get(desc_idx as usize) {
                            let done = match desc {
                                ForDesc::IterNext { done, .. }
                                | ForDesc::RangeNext { done, .. } => Some(*done),
                                _ => None,
                            };
                            if let Some(label) = done {
                                if let Some(to) = self.label_position(label) {
                                    add_cfg_edge(&mut succ, idx, to);
                                }
                            }
                        }
                    }
                }
                CoreOp::DispatchFinally => {
                    if let LirOperand::FinallyDesc(desc_idx) = inst.a {
                        if let Some(desc) = self.function.finally_descs.get(desc_idx as usize) {
                            let mut targets = vec![Some(desc.after)];
                            if let Some(outer) = &desc.outer {
                                targets.push(Some(outer.finally));
                            }
                            if let Some(outer) = &desc.outer_jump {
                                targets.push(Some(outer.finally));
                            }
                            targets.push(desc.break_target);
                            targets.push(desc.continue_target);
                            for label in targets.into_iter().flatten() {
                                if let Some(to) = self.label_position(label) {
                                    add_cfg_edge(&mut succ, idx, to);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for meta in &self.function.awaits {
            if let Some(from) = self.label_position(meta.await_label) {
                if let Some(to) = self.label_position(meta.resume) {
                    add_cfg_edge(&mut succ, from, to);
                }
                if let Some(handler) = meta.error_handler {
                    if let Some(to) = self.label_position(handler) {
                        // Await error propagation clears active inline cleanup
                        // ranges covering the await and enters the handler
                        // through its try-state waterline.
                        let mut clears = inline_clears[from].clone();
                        if let Some(try_id) = meta.error_try_id {
                            if let Some(state) =
                                self.function.try_states.get(try_id.index())
                            {
                                let clear = EdgeClear::Range(Watermark {
                                    base: state.waterline as u32,
                                    end: 0,
                                });
                                if !clears.contains(&clear) {
                                    clears.push(clear);
                                }
                            }
                        }
                        for state in &self.function.try_states {
                            if state.handler == handler {
                                let clear = EdgeClear::Range(Watermark {
                                    base: state.waterline as u32,
                                    end: 0,
                                });
                                if !clears.contains(&clear) {
                                    clears.push(clear);
                                }
                            }
                        }
                        add_cfg_edge_with_clears(&mut succ, from, to, clears);
                    }
                }
            }
        }
        for handler in &self.function.exception_table {
            let Some(to) = self.label_position(handler.target) else {
                continue;
            };
            let start = handler.start as usize;
            let end = (handler.end as usize).min(n);
            if start >= end {
                continue;
            }
            // Exception dispatch clears inline cleanup ranges active at the
            // faulting instruction, then clears registers above the handler
            // waterline on handler entry.
            let waterline_clear = EdgeClear::Range(Watermark {
                base: handler.waterline as u32,
                end: 0,
            });
            for idx in start..end {
                if self.keep.get(idx).copied().unwrap_or(false) {
                    add_cfg_edge_with_clear(&mut succ, idx, to, waterline_clear);
                    for &clear in &inline_clears[idx] {
                        add_cfg_edge_with_clear(&mut succ, idx, to, clear);
                    }
                }
            }
        }
        let mut pred: Vec<Vec<usize>> = vec![Vec::new(); n];
        for from in 0..n {
            for edge in &succ[from] {
                pred[edge.to].push(from);
            }
        }
        InstGraph {
            succ,
            pred,
            entry: self.label_position(self.function.entry),
        }
    }

    /// True when every control-flow path from the function entry to `site`
    /// passes through `producer`.
    fn producer_dominates_site(&self, cfg: &InstGraph, producer: usize, site: usize) -> bool {
        let Some(entry) = cfg.entry else {
            return false;
        };
        if entry == producer {
            return true;
        }
        let mut seen = vec![false; self.len];
        seen[entry] = true;
        let mut stack = vec![entry];
        while let Some(node) = stack.pop() {
            if node == site {
                return false;
            }
            for edge in &cfg.succ[node] {
                let next = edge.to;
                if next == producer || seen[next] {
                    continue;
                }
                if next == site {
                    return false;
                }
                seen[next] = true;
                stack.push(next);
            }
        }
        true
    }

    /// True when the value loaded from `local` at `producer` is guaranteed
    /// to still equal `local` on every execution that reaches `site`.
    ///
    /// This is CFG-aware: a clobber reachable from the producer through a
    /// branch, loop back-edge, or exception handler rejects the rewrite even
    /// when the clobbering instruction is laid out outside the linear range
    /// between the producer and the site. Revisiting the producer reloads the
    /// local, so a clobber on a path back to the producer is harmless.
    fn local_unmodified_along_cfg(
        &self,
        cfg: &InstGraph,
        producer: usize,
        site: usize,
        local: u16,
    ) -> bool {
        if producer >= self.len
            || site >= self.len
            || !self.keep[producer]
            || !self.keep[site]
            || !self.producer_dominates_site(cfg, producer, site)
        {
            return false;
        }
        if producer == site {
            return true;
        }
        // Instructions that can reach `site` without passing through the
        // producer again. The producer is a boundary because executing it
        // reloads `local` (and the tracked temporary) from the local slot.
        let mut can_reach_site = vec![false; self.len];
        can_reach_site[site] = true;
        let mut queue = VecDeque::from([site]);
        while let Some(node) = queue.pop_front() {
            for &pred in &cfg.pred[node] {
                if can_reach_site[pred] {
                    continue;
                }
                can_reach_site[pred] = true;
                if pred != producer {
                    queue.push_back(pred);
                }
            }
        }
        if !can_reach_site[producer] {
            return false;
        }
        // Walk every instruction reachable from the producer along a path
        // that can still reach the site. The site itself is not a barrier:
        // a loop may reach the clone again after clobbering the local.
        let mut seen = vec![false; self.len];
        seen[producer] = true;
        let mut stack = vec![producer];
        let mut reaches_site = false;
        while let Some(node) = stack.pop() {
            if node == site {
                reaches_site = true;
            }
            if node != producer
                && self.inst_clobbers_local(&self.function.insts[node], local)
            {
                return false;
            }
            for edge in &cfg.succ[node] {
                let next = edge.to;
                if next == producer || !can_reach_site[next] {
                    continue;
                }
                if edge
                    .clears
                    .iter()
                    .any(|&clear| self.edge_clear_clobbers_local(clear, local))
                {
                    return false;
                }
                if seen[next] {
                    continue;
                }
                seen[next] = true;
                stack.push(next);
            }
        }
        reaches_site
    }

    /// Labels that are actual control-flow targets (or entry/metadata
    /// anchors). Block layout labels that no jump/metadata references are
    /// only diagnostic markers and must not block straight-line peepholes.
    fn control_referenced_labels(&self) -> HashSet<LabelId> {
        let mut set = HashSet::new();
        set.insert(self.function.entry);
        for inst in &self.function.insts {
            if let Some(target) = inst.target {
                set.insert(target);
            }
        }
        for desc in &self.function.finally_descs {
            set.insert(desc.after);
            if let Some(outer) = desc.outer {
                set.insert(outer.finally);
            }
            if let Some(outer) = desc.outer_jump {
                set.insert(outer.finally);
            }
            if let Some(target) = desc.break_target {
                set.insert(target);
            }
            if let Some(target) = desc.continue_target {
                set.insert(target);
            }
        }
        for meta in &self.function.awaits {
            set.insert(meta.await_label);
            set.insert(meta.resume);
            if let Some(target) = meta.error_handler {
                set.insert(target);
            }
        }
        for desc in &self.function.for_descs {
            match desc {
                ForDesc::IterNext { done, .. } | ForDesc::RangeNext { done, .. } => {
                    set.insert(*done);
                }
                _ => {}
            }
        }
        for state in &self.function.try_states {
            set.insert(state.handler);
            set.insert(state.landing);
        }
        for handler in &self.function.exception_table {
            set.insert(handler.target);
        }
        set
    }
    fn operand_is_known_scalar(
        &self,
        operand: LirOperand,
        scalar_regs: &HashSet<Register>,
    ) -> bool {
        match operand {
            LirOperand::Const(id) => self.function.constants
                .get(id.index())
                .is_some_and(lower_const_is_scalar),
            LirOperand::Register(reg) => {
                if reg >= self.function.local_count {
                    scalar_regs.contains(&reg)
                } else {
                    self.facts.scalar_locals.contains(&reg)
                }
            }
            _ => false,
        }
    }

    fn pure_scalar_builtin_call(&self, inst: &LirInst) -> Option<(usize, Vec<LirValue>)> {
        if inst.op != CoreOp::Call {
            return None;
        }
        let LirOperand::CallDesc(idx) = inst.b else {
            return None;
        };
        let desc = self.function.calls.get(idx as usize)?;
        if !desc.kwargs.is_empty() {
            return None;
        }
        let LirValue::Const(const_id) = desc.callee else {
            return None;
        };
        let name = match self.function.constants.get(const_id.index()) {
            Some(Value::BuiltinRef(name)) => *name,
            Some(Value::Builtin(name)) => name.as_str(),
            _ => return None,
        };
        if !matches!(name, "length" | "integer" | "float" | "boolean" | "abs") {
            return None;
        }
        Some((idx as usize, desc.args.clone()))
    }
    /// Remove redundant local load/store round-trips, fold constant loads and
    /// operation results directly into local registers, and drop the dead
    /// temp clears left behind. This keeps the 73-op ISA while approximating
    /// the legacy specialized ADD_CONST/register-local forms.
    fn peephole_optimize(&mut self) {
        let len = self.function.insts.len();
        if len == 0 {
            return;
        }
        if len == 1
            && matches!(self.function.insts[0].op, CoreOp::Return | CoreOp::ReturnNone)
        {
            return;
        }
        self.len = len;
        self.keep = vec![true; len];
        self.referenced_labels = self.control_referenced_labels();
        self.scalar_regs.clear();
        for (value, class) in &self.facts.value_classes {
            if *class == ValueClass::Scalar {
                if let Some(&reg) = self.function.value_registers.get(value) {
                    if reg >= self.function.local_count {
                        self.scalar_regs.insert(reg);
                    }
                }
            }
        }

        loop {
            self.changed = false;
            self.rule_0();
            self.rule_0f();
            self.rule_0i();
            self.rule_0g();
            self.rule_0h();
            self.rule_0b();
            self.rule_1();
            self.rule_2();
            self.rule_2b();
            self.rule_m3();
            self.rule_b();
            self.rule_m2();
            self.rule_n();
            self.rule_a();
            self.rule_x();
            self.rule_s();
            self.rule_c();
            self.rule_y();
            self.rule_bp();
            self.rule_mc();
            self.rule_g();
            self.rule_z();
            self.rule_ap();
            self.rule_t2();
            self.rule_t();
            self.rule_r1();
            self.rule_3();
            self.rule_0c();
            self.rule_0d();
            self.rule_bc();
            self.rule_0e();
            self.rule_j1();
            self.rule_j0();
            self.rule_d();
            if self.changed {
                continue;
            }
            self.rule_f();
            break;
        }

        let keep = std::mem::take(&mut self.keep);
        if keep.iter().all(|&kept| kept) {
            return;
        }
        let mut write = 0usize;
        for read in 0..len {
            if keep[read] {
                if write != read {
                    self.function.insts.swap(read, write);
                }
                write += 1;
            }
        }
        self.function.insts.truncate(write);
        let new_len = write;
        if new_len == 0 {
            self.function.exception_table.clear();
            return;
        }
        let map_index = |old: usize| -> u32 {
            let bound = old.min(len);
            let kept = keep[..bound].iter().filter(|&&k| k).count() as u32;
            kept.min(new_len as u32 - 1)
        };
        for target in &mut self.labels {
            if let Some(old) = *target {
                *target = Some(map_index(old as usize));
            }
        }
        let mut write = 0usize;
        for read in 0..self.function.block_spans.len() {
            let mut span = self.function.block_spans[read];
            let start = map_index(span.start as usize);
            let end = if (span.end as usize) <= len {
                let bound = span.end as usize;
                keep[..bound].iter().filter(|&&k| k).count() as u32
            } else {
                new_len as u32
            };
            if start < end {
                span.start = start;
                span.end = end;
                self.function.block_spans[write] = span;
                write += 1;
            }
        }
        self.function.block_spans.truncate(write);
        let mut write = 0usize;
        for read in 0..self.function.inline_ranges.len() {
            let mut range = self.function.inline_ranges[read];
            let map_range = |old: u32| -> u32 {
                let old = old as usize;
                if old >= len {
                    new_len as u32
                } else {
                    keep[..old].iter().filter(|&&k| k).count() as u32
                }
            };
            let start = map_range(range.start);
            let end = map_range(range.end);
            if start < end {
                range.start = start;
                range.end = end;
                self.function.inline_ranges[write] = range;
                write += 1;
            }
        }
        self.function.inline_ranges.truncate(write);
        let old_handlers = std::mem::take(&mut self.function.exception_table);
        let mut remapped: Vec<LirExceptionHandler> = Vec::with_capacity(old_handlers.len());
        for mut handler in old_handlers {
            let start = map_index(handler.start as usize);
            let end = if (handler.end as usize) <= len {
                let bound = handler.end as usize;
                keep[..bound].iter().filter(|&&k| k).count() as u32
            } else {
                new_len as u32
            };
            if start >= end {
                continue;
            }
            handler.start = start;
            handler.end = end;
            if let Some(last) = remapped.last_mut() {
                if last.end == handler.start
                    && last.target == handler.target
                    && last.action == handler.action
                    && last.try_id == handler.try_id
                    && last.waterline == handler.waterline
                {
                    last.end = handler.end;
                    continue;
                }
            }
            remapped.push(handler);
        }
        self.function.exception_table = remapped;
    }

}

fn has_referenced_label_between(
    labels: &[Option<u32>],
    referenced: &HashSet<LabelId>,
    start: usize,
    end: usize,
    include_end: bool,
) -> bool {
    for (id, target) in labels.iter().enumerate() {
        if !referenced.contains(&LabelId(id as u32)) {
            continue;
        }
        if let Some(pos) = *target {
            let pos = pos as usize;
            if pos > start && (pos < end || (include_end && pos == end)) {
                return true;
            }
        }
    }
    false
}

fn next_kept_at_or_after(keep: &[bool], pos: usize) -> Option<usize> {
    (pos..keep.len()).find(|&index| keep[index])
}

fn add_cfg_edge(succ: &mut [Vec<CfgEdge>], from: usize, to: usize) {
    if !succ[from].iter().any(|edge| edge.to == to) {
        succ[from].push(CfgEdge {
            to,
            clears: Vec::new(),
        });
    }
}

fn add_cfg_edge_with_clear(
    succ: &mut [Vec<CfgEdge>],
    from: usize,
    to: usize,
    clear: EdgeClear,
) {
    add_cfg_edge(succ, from, to);
    let edge = succ[from]
        .iter_mut()
        .find(|edge| edge.to == to)
        .expect("edge was just inserted");
    if !edge.clears.contains(&clear) {
        edge.clears.push(clear);
    }
}

fn add_cfg_edge_with_clears(
    succ: &mut [Vec<CfgEdge>],
    from: usize,
    to: usize,
    clears: impl IntoIterator<Item = EdgeClear>,
) {
    add_cfg_edge(succ, from, to);
    let edge = succ[from]
        .iter_mut()
        .find(|edge| edge.to == to)
        .expect("edge was just inserted");
    for clear in clears {
        if !edge.clears.contains(&clear) {
            edge.clears.push(clear);
        }
    }
}

fn inst_direct_read_count(inst: &LirInst, reg: Register) -> usize {
    let mut count = 0usize;
    for desc in inst.op.meta().operands {
        if !matches!(desc.role, OperandRole::Read | OperandRole::ReadWrite) {
            continue;
        }
        let operand = match desc.slot {
            OperandSlot::A => inst.a,
            OperandSlot::B => inst.b,
            OperandSlot::C => inst.c,
            OperandSlot::Extra => continue,
        };
        if operand == LirOperand::Register(reg) {
            count += 1;
        }
    }
    count
}

fn rewrite_inst_direct_reads(inst: &mut LirInst, from: Register, to: Register) -> usize {
    let mut changed = 0usize;
    let slots: Vec<OperandSlot> = inst
        .op
        .meta()
        .operands
        .iter()
        .filter(|desc| matches!(desc.role, OperandRole::Read | OperandRole::ReadWrite))
        .map(|desc| desc.slot)
        .collect();
    for slot in slots {
        let operand = match slot {
            OperandSlot::A => &mut inst.a,
            OperandSlot::B => &mut inst.b,
            OperandSlot::C => &mut inst.c,
            OperandSlot::Extra => continue,
        };
        if *operand == LirOperand::Register(from) {
            *operand = LirOperand::Register(to);
            changed += 1;
        }
    }
    changed
}

fn lir_value_uses_reg(value: LirValue, reg: Register) -> usize {
    usize::from(value == LirValue::Reg(reg))
}

fn rewrite_lir_value(value: &mut LirValue, from: Register, to: Register) -> usize {
    if *value == LirValue::Reg(from) {
        *value = LirValue::Reg(to);
        1
    } else {
        0
    }
}

fn place_desc_uses_reg(place: &PlaceDesc, reg: Register) -> usize {
    place
        .segments
        .iter()
        .map(|segment| match segment {
            PlaceSegmentDesc::Index(value) => lir_value_uses_reg(*value, reg),
            PlaceSegmentDesc::Attr(_) => 0,
        })
        .sum()
}

fn rewrite_place_desc(place: &mut PlaceDesc, from: Register, to: Register) -> usize {
    let mut changed = 0usize;
    for segment in &mut place.segments {
        if let PlaceSegmentDesc::Index(value) = segment {
            changed += rewrite_lir_value(value, from, to);
        }
    }
    changed
}

fn pattern_desc_uses_reg(pattern: &PatternDesc, reg: Register) -> usize {
    match pattern {
        PatternDesc::Wildcard
        | PatternDesc::Bind(_)
        | PatternDesc::TypedBind { .. }
        | PatternDesc::TypeTest(_)
        | PatternDesc::Literal(_) => 0,
        PatternDesc::List(items) => items
            .iter()
            .map(|item| pattern_desc_uses_reg(item, reg))
            .sum(),
        PatternDesc::Variant {
            fields,
            resolved_head,
            ..
        } => {
            let head = resolved_head.map_or(0, |value| lir_value_uses_reg(value, reg));
            head + fields
                .iter()
                .map(|(_, sub)| pattern_desc_uses_reg(sub, reg))
                .sum::<usize>()
        }
    }
}

fn rewrite_pattern_desc(pattern: &mut PatternDesc, from: Register, to: Register) -> usize {
    match pattern {
        PatternDesc::Wildcard
        | PatternDesc::Bind(_)
        | PatternDesc::TypedBind { .. }
        | PatternDesc::TypeTest(_)
        | PatternDesc::Literal(_) => 0,
        PatternDesc::List(items) => items
            .iter_mut()
            .map(|item| rewrite_pattern_desc(item, from, to))
            .sum(),
        PatternDesc::Variant {
            fields,
            resolved_head,
            ..
        } => {
            let mut changed = 0usize;
            if let Some(head) = resolved_head {
                changed += rewrite_lir_value(head, from, to);
            }
            for (_, sub) in fields {
                changed += rewrite_pattern_desc(sub, from, to);
            }
            changed
        }
    }
}

fn construct_desc_uses_reg(desc: &ConstructDesc, reg: Register) -> usize {
    match desc {
        ConstructDesc::CheckHead { head } => lir_value_uses_reg(*head, reg),
        ConstructDesc::PrepareHead { head, .. } => lir_value_uses_reg(*head, reg),
        ConstructDesc::Construct { head, fields } => {
            let head_count = match head {
                ConstructHeadDesc::Value(value) => lir_value_uses_reg(*value, reg),
                ConstructHeadDesc::Dotted { head, variant_selected, .. } => {
                    lir_value_uses_reg(*head, reg)
                        + lir_value_uses_reg(*variant_selected, reg)
                }
            };
            head_count
                + fields
                    .iter()
                    .map(|(_, value)| lir_value_uses_reg(*value, reg))
                    .sum::<usize>()
        }
    }
}

fn rewrite_construct_desc(desc: &mut ConstructDesc, from: Register, to: Register) -> usize {
    match desc {
        ConstructDesc::CheckHead { head } => rewrite_lir_value(head, from, to),
        ConstructDesc::PrepareHead { head, .. } => rewrite_lir_value(head, from, to),
        ConstructDesc::Construct { head, fields } => {
            let mut changed = 0usize;
            match head {
                ConstructHeadDesc::Value(value) => {
                    changed += rewrite_lir_value(value, from, to);
                }
                ConstructHeadDesc::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    changed += rewrite_lir_value(head, from, to);
                    changed += rewrite_lir_value(variant_selected, from, to);
                }
            }
            for (_, value) in fields {
                changed += rewrite_lir_value(value, from, to);
            }
            changed
        }
    }
}

fn visit_lir_value_read_reg(value: LirValue, visit: &mut impl FnMut(Register)) {
    if let LirValue::Reg(reg) = value {
        visit(reg);
    }
}

fn visit_place_read_regs(place: &PlaceDesc, visit: &mut impl FnMut(Register)) {
    for segment in &place.segments {
        if let PlaceSegmentDesc::Index(value) = segment {
            visit_lir_value_read_reg(*value, visit);
        }
    }
}

fn visit_pattern_write_regs(pattern: &PatternDesc, visit: &mut impl FnMut(Register)) {
    match pattern {
        PatternDesc::Bind(LirBindingTarget::Register(target))
        | PatternDesc::TypedBind {
            target: LirBindingTarget::Register(target),
            ..
        } => visit(*target),
        PatternDesc::List(items) => {
            for item in items {
                visit_pattern_write_regs(item, visit);
            }
        }
        PatternDesc::Variant { fields, .. } => {
            for (_, sub) in fields {
                visit_pattern_write_regs(sub, visit);
            }
        }
        PatternDesc::Wildcard
        | PatternDesc::Bind(_)
        | PatternDesc::TypedBind { .. }
        | PatternDesc::TypeTest(_)
        | PatternDesc::Literal(_) => {}
    }
}

fn visit_pattern_read_regs(pattern: &PatternDesc, visit: &mut impl FnMut(Register)) {
    match pattern {
        PatternDesc::Wildcard
        | PatternDesc::Bind(_)
        | PatternDesc::TypedBind { .. }
        | PatternDesc::TypeTest(_)
        | PatternDesc::Literal(_) => {}
        PatternDesc::List(items) => {
            for item in items {
                visit_pattern_read_regs(item, visit);
            }
        }
        PatternDesc::Variant {
            fields,
            resolved_head,
            ..
        } => {
            if let Some(value) = resolved_head {
                visit_lir_value_read_reg(*value, visit);
            }
            for (_, sub) in fields {
                visit_pattern_read_regs(sub, visit);
            }
        }
    }
}

fn visit_construct_read_regs(desc: &ConstructDesc, visit: &mut impl FnMut(Register)) {
    match desc {
        ConstructDesc::CheckHead { head } => visit_lir_value_read_reg(*head, visit),
        ConstructDesc::PrepareHead { head, .. } => visit_lir_value_read_reg(*head, visit),
        ConstructDesc::Construct { head, fields } => {
            match head {
                ConstructHeadDesc::Value(value) => visit_lir_value_read_reg(*value, visit),
                ConstructHeadDesc::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    visit_lir_value_read_reg(*head, visit);
                    visit_lir_value_read_reg(*variant_selected, visit);
                }
            }
            for (_, value) in fields {
                visit_lir_value_read_reg(*value, visit);
            }
        }
    }
}

fn pattern_binds_register(pattern: &PatternDesc, reg: u16) -> bool {
    match pattern {
        PatternDesc::Bind(LirBindingTarget::Register(target)) => *target == reg,
        PatternDesc::TypedBind { target: LirBindingTarget::Register(target), .. } => *target == reg,
        PatternDesc::List(items) => items.iter().any(|item| pattern_binds_register(item, reg)),
        PatternDesc::Variant { fields, .. } => fields
            .iter()
            .any(|(_, sub)| pattern_binds_register(sub, reg)),
        _ => false,
    }
}

fn is_aliasable_binary_result_op(op: CoreOp) -> bool {
    matches!(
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
    )
}

fn is_simple_register_producer(op: CoreOp) -> bool {
    matches!(
        op,
        CoreOp::LoadConst
            | CoreOp::LoadNone
            | CoreOp::LoadTrue
            | CoreOp::LoadFalse
            | CoreOp::LoadLocal
            | CoreOp::LoadGlobal
            | CoreOp::LoadCapture
            | CoreOp::LoadName
            | CoreOp::UnaryNeg
            | CoreOp::UnaryNot
            | CoreOp::UnaryBitNot
            | CoreOp::Add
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
            | CoreOp::Truthy
            | CoreOp::GetAttr
            | CoreOp::GetIndex
            | CoreOp::Slice
            | CoreOp::Format
            | CoreOp::MakeList
            | CoreOp::MakeMap
            | CoreOp::MakeClosure
            | CoreOp::Call
            | CoreOp::MethodCall
    )
}

fn is_local_foldable_producer(op: CoreOp) -> bool {
    matches!(
        op,
        CoreOp::LoadConst
            | CoreOp::UnaryNeg
            | CoreOp::UnaryNot
            | CoreOp::UnaryBitNot
            | CoreOp::Add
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
            | CoreOp::Truthy
            | CoreOp::GetAttr
            | CoreOp::GetIndex
            | CoreOp::Slice
            | CoreOp::MakeList
            | CoreOp::MakeMap
            | CoreOp::MakeClosure
            | CoreOp::Call
            | CoreOp::MethodCall
            | CoreOp::Construct
    )
}

