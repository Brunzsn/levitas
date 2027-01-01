//! SSA-to-LIR lowering for the 73-op core ISA (IR.md).
//!
//! The lowering requires a verified committed `CFunction` (block-parameter
//! SSA) and:
//!
//! * eliminates block parameters with parallel copies at each predecessor
//!   edge, using temporary registers for cycles and the reserved copy-scratch
//!   local for non-destructive duplicates;
//! * allocates fixed frame slots for locals/params/self/captures and a
//!   deterministic slot per SSA value, plus loop blocks and scratch temps;
//! * lowers every committed SSA operation to `CoreOp` instructions and
//!   descriptor side-table records while preserving source lines and effects;
//! * lowers symbolic control flow, exception tables/try state, await
//!   spill/resume metadata, cleanup markers, and Safepoint/LOOP_JUMP.
//!
//! The committed SSA builder already expands `finally` into explicit CFG
//! clones with completion carried in block parameters. Lowering therefore
//! represents normal/error/return/break/continue finally paths as explicit
//! code and exception-table handlers (never as optimizer-visible dispatch
//! control flow); the try-state metadata and finally-dispatch side table are
//! retained for later SSA passes and checked by the LIR verifier.

use super::*;
use crate::analysis::*;
pub use crate::error::LowerError;
use crate::core_isa::CoreOp;
use crate::plan::{HandlerPlan, LoweringPlan, new_label};
use levitas_ir::ssa::{CFunction, FlowKind, InstKind, Terminator};
use std::collections::{BTreeSet, HashMap};


/// Lower one verified SSA function to LIR.
pub fn lower_function(function: &CFunction) -> Result<LFunction, LowerError> {
    levitas_ir::ssa::verify_function(function).map_err(LowerError::SsaVerificationFailed)?;
    Lowerer::new(function.clone())?.run()
}

/// Lower an SSA function that was already verified by the caller, consuming
/// it so SSA blocks and metadata can be moved instead of cloned.
pub fn lower_function_owned_verified(
    function: CFunction,
) -> Result<LFunction, LowerError> {
    Lowerer::new(function)?.run()
}

/// Lower a sequence of verified SSA functions in order.
pub fn lower_functions(functions: &[CFunction]) -> Result<Vec<LFunction>, LowerError> {
    functions.iter().map(lower_function).collect()
}

// ---- prepass data ------------------------------------------------------------


#[derive(Debug, Clone, Copy)]
struct CopyAction {
    dest: Register,
    src: LirValue,
}

pub(crate) struct Lowerer {
    pub(crate) function: CFunction,
    pub(crate) plan: LoweringPlan,
    block_params: Vec<Vec<ValueId>>,
    pub(crate) block_inst_lens: Vec<usize>,
    pub(crate) temp_cursor: Register,
    temp_high: Register,
    pub(crate) insts: Vec<LirInst>,
    protected: Vec<Option<BlockId>>,
    block_spans: Vec<LirBlockSpan>,
    // descriptor tables
    list_descs: Vec<ListDesc>,
    map_descs: Vec<MapDesc>,
    attr_descs: Vec<AttrDesc>,
    index_descs: Vec<IndexDesc>,
    slice_descs: Vec<SliceDesc>,
    format_descs: Vec<FormatDesc>,
    calls: Vec<CallDesc>,
    methods: Vec<MethodDesc>,
    assigns: Vec<AssignDesc>,
    constructs: Vec<ConstructDesc>,
    variant_heads: Vec<VariantHeadDesc>,
    raises: Vec<RaiseDesc>,
    binding_targets: Vec<LirBindingTarget>,
    for_descs: Vec<ForDesc>,
    finally_descs: Vec<FinallyDesc>,
    pub(crate) inline_ranges: Vec<InlineCleanupRange>,
    deferred_branch_edges: Vec<(LabelId, BlockId, Vec<Operand>)>,
    // plans
    await_metas: Vec<AwaitMeta>,
    pub(crate) pending_cleanup_start: Option<(u32, CleanupId)>,
    pub(crate) current_init_locals: Vec<u64>,
    pub(crate) forwardable_loads: Vec<usize>,
}

impl Lowerer {
    fn new(function: CFunction) -> Result<Self, LowerError> {
        let plan = LoweringPlan::build(&function)?;
        let temp_cursor = plan.scratch_base;
        let current_init_locals = vec![0u64; plan.init_words];
        Ok(Self {
            function,
            plan,
            block_params: Vec::new(),
            block_inst_lens: Vec::new(),
            temp_cursor,
            temp_high: temp_cursor,
            insts: Vec::new(),
            protected: Vec::new(),
            block_spans: Vec::new(),
            list_descs: Vec::new(),
            map_descs: Vec::new(),
            attr_descs: Vec::new(),
            index_descs: Vec::new(),
            slice_descs: Vec::new(),
            format_descs: Vec::new(),
            calls: Vec::new(),
            methods: Vec::new(),
            assigns: Vec::new(),
            constructs: Vec::new(),
            variant_heads: Vec::new(),
            raises: Vec::new(),
            binding_targets: Vec::new(),
            for_descs: Vec::new(),
            finally_descs: Vec::new(),
            inline_ranges: Vec::new(),
            deferred_branch_edges: Vec::new(),
            await_metas: Vec::new(),
            pending_cleanup_start: None,
            current_init_locals,
            forwardable_loads: Vec::with_capacity(32),
        })
    }

    // ---- emission helpers ------------------------------------------------

    fn fresh_label(&mut self) -> Result<LabelId, LowerError> {
        new_label(&mut self.plan.labels)
    }

    fn place_label(&mut self, label: LabelId) -> Result<(), LowerError> {
        let index = label.index();
        if index >= self.plan.labels.len() {
            return Err(LowerError::UnplacedLabel(label));
        }
        if self.plan.labels[index].is_some() {
            return Err(LowerError::DuplicateLabelPlacement(label));
        }
        self.plan.labels[index] =
            Some(u32::try_from(self.insts.len()).map_err(|_| LowerError::DescriptorOverflow)?);
        Ok(())
    }

    pub(crate) fn push_inst(&mut self, inst: LirInst) -> Result<(), LowerError> {
        if inst.op == CoreOp::Wide {
            return Err(LowerError::UnsupportedOperation {
                op: "WIDE (encoding prefix is not a semantic LIR instruction)",
                line: inst.line,
            });
        }
        self.insts.push(inst);
        self.protected.push(None);
        Ok(())
    }

    fn alloc_scratch(&mut self) -> Result<Register, LowerError> {
        if self.temp_cursor == u16::MAX {
            return Err(LowerError::RegisterOverflow);
        }
        let reg = self.temp_cursor;
        self.temp_cursor += 1;
        if self.temp_cursor > self.temp_high {
            self.temp_high = self.temp_cursor;
        }
        Ok(reg)
    }

    pub(crate) fn reg(&self, value: ValueId) -> Result<Register, LowerError> {
        self.plan.value_regs
            .get(&value)
            .copied()
            .ok_or(LowerError::MissingValueRegister(value))
    }

    pub(crate) fn value_operand(&self, operand: Operand) -> Result<LirValue, LowerError> {
        match operand {
            Operand::Value(value) => Ok(LirValue::Reg(self.reg(value)?)),
            Operand::Const(id) => Ok(LirValue::Const(id)),
        }
    }

    pub(crate) fn binary_operand(&self, operand: Operand) -> Result<LirOperand, LowerError> {
        match operand {
            Operand::Value(value) => Ok(LirOperand::Register(self.reg(value)?)),
            Operand::Const(id) => Ok(LirOperand::Const(id)),
        }
    }

    pub(crate) fn materialize_reg(&mut self, operand: Operand, line: Line) -> Result<Register, LowerError> {
        match operand {
            Operand::Value(value) => self.reg(value),
            Operand::Const(id) => {
                let dst = self.alloc_scratch()?;
                self.push_inst(LirInst::new(
                    CoreOp::LoadConst,
                    LirOperand::Register(dst),
                    LirOperand::Const(id),
                    LirOperand::None,
                    None,
                    line,
                ))?;
                Ok(dst)
            }
        }
    }

    pub(crate) fn add_list_desc(&mut self, desc: ListDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.list_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.list_descs.push(desc);
        Ok(index)
    }

    pub(crate) fn add_map_desc(&mut self, desc: MapDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.map_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.map_descs.push(desc);
        Ok(index)
    }

    pub(crate) fn add_attr_desc(&mut self, desc: AttrDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.attr_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.attr_descs.push(desc);
        Ok(index)
    }

    pub(crate) fn add_index_desc(&mut self, desc: IndexDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.index_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.index_descs.push(desc);
        Ok(index)
    }

    pub(crate) fn add_slice_desc(&mut self, desc: SliceDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.slice_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.slice_descs.push(desc);
        Ok(index)
    }

    pub(crate) fn add_format_desc(&mut self, desc: FormatDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.format_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.format_descs.push(desc);
        Ok(index)
    }

    pub(crate) fn add_call_desc(&mut self, desc: CallDesc) -> Result<u32, LowerError> {
        let index = u32::try_from(self.calls.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.calls.push(desc);
        Ok(index)
    }

    pub(crate) fn add_method_desc(&mut self, desc: MethodDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.methods.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.methods.push(desc);
        Ok(index)
    }

    pub(crate) fn add_assign_desc(&mut self, desc: AssignDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.assigns.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.assigns.push(desc);
        Ok(index)
    }

    pub(crate) fn add_construct_desc(&mut self, desc: ConstructDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.constructs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.constructs.push(desc);
        Ok(index)
    }

    pub(crate) fn add_variant_head_desc(&mut self, desc: VariantHeadDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.variant_heads.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.variant_heads.push(desc);
        Ok(index)
    }

    pub(crate) fn add_raise_desc(&mut self, desc: RaiseDesc) -> Result<u32, LowerError> {
        let index = u32::try_from(self.raises.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.raises.push(desc);
        Ok(index)
    }

    pub(crate) fn add_binding_target(&mut self, target: LirBindingTarget) -> Result<u32, LowerError> {
        let index = u32::try_from(self.binding_targets.len())
            .map_err(|_| LowerError::DescriptorOverflow)?;
        self.binding_targets.push(target);
        Ok(index)
    }

    pub(crate) fn add_for_desc(&mut self, desc: ForDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.for_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.for_descs.push(desc);
        Ok(index)
    }

    // ---- clone/drop ------------------------------------------------------

    pub(crate) fn emit_clone_value(
        &mut self,
        source: Register,
        destination: Register,
        line: Line,
    ) -> Result<(), LowerError> {
        if source < self.plan.local_count {
            self.push_inst(LirInst::new(
                CoreOp::LoadLocal,
                LirOperand::Register(destination),
                LirOperand::Local(LocalId(source)),
                LirOperand::None,
                None,
                line,
            ))
        } else {
            let scratch = self.plan.copy_scratch_local
                .ok_or(LowerError::MissingCopyScratch)?;
            self.push_inst(LirInst::new(
                CoreOp::StoreLocal,
                LirOperand::Local(scratch),
                LirOperand::Register(source),
                LirOperand::None,
                None,
                line,
            ))?;
            self.push_inst(LirInst::new(
                CoreOp::LoadLocal,
                LirOperand::Register(destination),
                LirOperand::Local(scratch),
                LirOperand::None,
                None,
                line,
            ))?;
            self.push_inst(LirInst::new(
                CoreOp::LoadNone,
                LirOperand::Register(scratch.0),
                LirOperand::None,
                LirOperand::None,
                None,
                line,
            ))
        }
    }

    /// Emit a direct local-slot store. Constants load straight into the
    /// local register, a self-copy is a no-op, and linear temporary sources
    /// are cleared after the copying STORE_LOCAL.
    pub(crate) fn emit_local_store(
        &mut self,
        local: LocalId,
        value: Operand,
        line: Line,
    ) -> Result<(), LowerError> {
        if local.index() >= self.plan.local_count as usize {
            return Err(LowerError::LocalOutOfRange(local));
        }
        if let Operand::Const(id) = value {
            self.push_inst(LirInst::new(
                CoreOp::LoadConst,
                LirOperand::Register(local.0),
                LirOperand::Const(id),
                LirOperand::None,
                None,
                line,
            ))?;
            return Ok(());
        }
        let src = self.materialize_reg(value, line)?;
        if src == local.0 {
            return Ok(());
        }
        self.push_inst(LirInst::new(
            CoreOp::StoreLocal,
            LirOperand::Local(local),
            LirOperand::Register(src),
            LirOperand::None,
            None,
            line,
        ))?;
        let consumed_linear_temp = src >= self.plan.local_count
            && match value {
                Operand::Const(_) => true,
                Operand::Value(value_id) => self
                    .function
                    .value_class(value_id)
                    .is_some_and(|class| class.is_linear()),
            };
        if consumed_linear_temp {
            self.push_inst(LirInst::new(
                CoreOp::LoadNone,
                LirOperand::Register(src),
                LirOperand::None,
                LirOperand::None,
                None,
                line,
            ))?;
        }
        Ok(())
    }

    pub(crate) fn emit_drop(&mut self, operand: Operand, line: Line) -> Result<(), LowerError> {
        match operand {
            Operand::Value(value) => {
                let reg = self.reg(value)?;
                self.push_inst(LirInst::new(
                    CoreOp::LoadNone,
                    LirOperand::Register(reg),
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    line,
                ))
            }
            Operand::Const(_) => Err(LowerError::UnsupportedDropOperand { line }),
        }
    }

    // ---- parallel copies / edges -----------------------------------------

    fn emit_parallel_copies(
        &mut self,
        target_block: BlockId,
        args: &[Operand],
    ) -> Result<(), LowerError> {
        let params = self.block_params[target_block.index()].clone();
        if params.len() != args.len() {
            return Err(LowerError::BlockParamArityMismatch {
                block: BlockId(0),
                target: target_block,
                expected: params.len(),
                found: args.len(),
            });
        }
        if params.is_empty() {
            return Ok(());
        }
        let mut actions: Vec<CopyAction> = Vec::with_capacity(params.len());
        let mut identity_preserved: BTreeSet<Register> = BTreeSet::new();
        let mut seen_dest: BTreeSet<Register> = BTreeSet::new();
        let mut source_counts: HashMap<Register, usize> = HashMap::new();
        for (param, arg) in params.iter().zip(args.iter()) {
            let dest = *self.plan.value_regs
                .get(param)
                .ok_or(LowerError::MissingValueRegister(*param))?;
            if !seen_dest.insert(dest) {
                return Err(LowerError::DuplicateCopyDestination(dest));
            }
            match arg {
                Operand::Value(value) => {
                    let src = self.reg(*value)?;
                    if src == dest {
                        identity_preserved.insert(dest);
                        if src >= self.plan.local_count {
                            *source_counts.entry(src).or_insert(0) += 1;
                        }
                        continue;
                    }
                    if src >= self.plan.local_count {
                        *source_counts.entry(src).or_insert(0) += 1;
                    }
                    actions.push(CopyAction {
                        dest,
                        src: LirValue::Reg(src),
                    });
                }
                Operand::Const(id) => actions.push(CopyAction {
                    dest,
                    src: LirValue::Const(*id),
                }),
            }
        }
        if actions.is_empty() {
            return Ok(());
        }

        let temp_sources: BTreeSet<Register> = actions
            .iter()
            .filter_map(|action| match action.src {
                LirValue::Reg(reg) if reg >= self.plan.local_count => Some(reg),
                _ => None,
            })
            .collect();
        let dests: BTreeSet<Register> = actions.iter().map(|action| action.dest).collect();
        let local_dests = actions.iter().any(|action| action.dest < self.plan.local_count);
        let duplicates = source_counts.values().any(|&count| count > 1);
        let identity_conflict = identity_preserved
            .iter()
            .any(|reg| source_counts.get(reg).copied().unwrap_or(0) > 0);
        let direct_ok = !local_dests
            && !duplicates
            && !identity_conflict
            && !temp_sources.iter().any(|src| dests.contains(src));

        if direct_ok {
            let line = Line::INTERNAL;
            for action in actions {
                match action.src {
                    LirValue::Const(id) => self.push_inst(LirInst::new(
                        CoreOp::LoadConst,
                        LirOperand::Register(action.dest),
                        LirOperand::Const(id),
                        LirOperand::None,
                        None,
                        line,
                    ))?,
                    LirValue::Reg(src) if src < self.plan.local_count => {
                        self.push_inst(LirInst::new(
                            CoreOp::LoadLocal,
                            LirOperand::Register(action.dest),
                            LirOperand::Local(LocalId(src)),
                            LirOperand::None,
                            None,
                            line,
                        ))?;
                    }
                    LirValue::Reg(src) => {
                        self.push_inst(LirInst::new(
                            CoreOp::MoveReg,
                            LirOperand::Register(action.dest),
                            LirOperand::Register(src),
                            LirOperand::None,
                            None,
                            line,
                        ))?;
                    }
                }
            }
            return Ok(());
        }

        // Staging path: read every temp source into a fresh scratch register
        // first, then write destinations. This handles swaps, larger cycles,
        // duplicate scalar sources, and identity-preserving edges.
        let mut stages: Vec<Option<Register>> = vec![None; actions.len()];
        for (index, action) in actions.iter().enumerate() {
            let LirValue::Reg(src) = action.src else {
                continue;
            };
            if src < self.plan.local_count {
                if local_dests {
                    let stage = self.alloc_scratch()?;
                    self.push_inst(LirInst::new(
                        CoreOp::LoadLocal,
                        LirOperand::Register(stage),
                        LirOperand::Local(LocalId(src)),
                        LirOperand::None,
                        None,
                        Line::INTERNAL,
                    ))?;
                    stages[index] = Some(stage);
                }
                continue;
            }
            let count = source_counts.get(&src).copied().unwrap_or(0);
            let preserve = identity_preserved.contains(&src) || count > 1;
            let stage = self.alloc_scratch()?;
            if preserve {
                let scratch = self.plan.copy_scratch_local
                    .ok_or(LowerError::MissingCopyScratch)?;
                let line = Line::INTERNAL;
                self.push_inst(LirInst::new(
                    CoreOp::StoreLocal,
                    LirOperand::Local(scratch),
                    LirOperand::Register(src),
                    LirOperand::None,
                    None,
                    line,
                ))?;
                self.push_inst(LirInst::new(
                    CoreOp::LoadLocal,
                    LirOperand::Register(stage),
                    LirOperand::Local(scratch),
                    LirOperand::None,
                    None,
                    line,
                ))?;
                self.push_inst(LirInst::new(
                    CoreOp::LoadNone,
                    LirOperand::Register(scratch.0),
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    line,
                ))?;
            } else {
                self.push_inst(LirInst::new(
                    CoreOp::MoveReg,
                    LirOperand::Register(stage),
                    LirOperand::Register(src),
                    LirOperand::None,
                    None,
                    Line::INTERNAL,
                ))?;
            }
            stages[index] = Some(stage);
        }
        for (index, action) in actions.iter().enumerate() {
            match action.src {
                LirValue::Const(id) => {
                    self.push_inst(LirInst::new(
                        CoreOp::LoadConst,
                        LirOperand::Register(action.dest),
                        LirOperand::Const(id),
                        LirOperand::None,
                        None,
                        Line::INTERNAL,
                    ))?;
                }
                LirValue::Reg(src) if src < self.plan.local_count => {
                    if let Some(stage) = stages[index] {
                        self.push_inst(LirInst::new(
                            CoreOp::MoveReg,
                            LirOperand::Register(action.dest),
                            LirOperand::Register(stage),
                            LirOperand::None,
                            None,
                            Line::INTERNAL,
                        ))?;
                    } else {
                        self.push_inst(LirInst::new(
                            CoreOp::LoadLocal,
                            LirOperand::Register(action.dest),
                            LirOperand::Local(LocalId(src)),
                            LirOperand::None,
                            None,
                            Line::INTERNAL,
                        ))?;
                    }
                }
                LirValue::Reg(_) => {
                    let stage = stages[index].ok_or(LowerError::MissingCopyScratch)?;
                    self.push_inst(LirInst::new(
                        CoreOp::MoveReg,
                        LirOperand::Register(action.dest),
                        LirOperand::Register(stage),
                        LirOperand::None,
                        None,
                        Line::INTERNAL,
                    ))?;
                }
            }
        }
        Ok(())
    }

    fn emit_edge_jump(
        &mut self,
        target: BlockId,
        args: &[Operand],
        fallthrough: Option<BlockId>,
    ) -> Result<(), LowerError> {
        self.emit_parallel_copies(target, args)?;
        if fallthrough == Some(target) {
            return Ok(());
        }
        let label = self.plan.block_labels[target.index()];
        self.push_inst(LirInst::new(
            CoreOp::Jump,
            LirOperand::None,
            LirOperand::None,
            LirOperand::None,
            Some(label),
            Line::INTERNAL,
        ))
    }

    // ---- block/slow lowering ---------------------------------------------

    fn run(mut self) -> Result<LFunction, LowerError> {
        let mut blocks = std::mem::take(&mut self.function.blocks);
        self.block_params.reserve(blocks.len());
        self.block_inst_lens.reserve(blocks.len());
        for block in &mut blocks {
            self.block_params.push(std::mem::take(&mut block.params));
            self.block_inst_lens.push(block.insts.len());
        }
        let order = layout_block_order(&blocks, self.function.entry);

        for (position, &block_id) in order.iter().enumerate() {
            let next_block = order.get(position + 1).copied();
            let block = &blocks[block_id.index()];
            let label = self.plan.block_labels[block_id.index()];
            let start =
                u32::try_from(self.insts.len()).map_err(|_| LowerError::DescriptorOverflow)?;
            self.place_label(label)?;
            self.current_init_locals.fill(0);
            let words = self.plan.init_words;
            if let Some(src) = self.plan.block_init_in
                .get(block_id.index() * words..(block_id.index() + 1) * words)
            {
                self.current_init_locals.copy_from_slice(src);
            }
            let mut pending_safepoint: Option<(Line, Option<BlockId>)> = None;
            for (index, inst) in block.insts.iter().enumerate() {
                if matches!(inst.kind, InstKind::Safepoint) {
                    if pending_safepoint.is_some() {
                        return Err(LowerError::UnsupportedSafepointPlacement {
                            block: block_id,
                            index,
                        });
                    }
                    pending_safepoint = Some((inst.line, inst.error_edge));
                    continue;
                }
                if matches!(inst.kind, InstKind::SafepointWaived) {
                    continue;
                }
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index,
                    });
                }
                let saved_cursor = self.temp_cursor;
                let inst_start = self.insts.len();
                self.lower_inst(block_id, index, inst)?;
                self.temp_cursor = saved_cursor;
                {
                    let function = &self.function;
                    let current = &mut self.current_init_locals;
                    for_each_ssa_inst_def_local(inst, function, |local| {
                        bitset_set(current, local);
                    });
                }
                if let Some(handler) = inst.error_edge {
                    for slot in &mut self.protected[inst_start..] {
                        *slot = Some(handler);
                    }
                }
            }
            let saved_cursor = self.temp_cursor;
            if let Some(&plan_index) = self.plan.block_next_plan.get(&block_id) {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: block.insts.len(),
                    });
                }
                let plan = self.plan.next_plans[plan_index].clone();
                self.emit_parallel_copies(plan.then_target, &plan.then_args)?;
                if next_block != Some(plan.then_target) {
                    let label = self.plan.block_labels[plan.then_target.index()];
                    self.push_inst(LirInst::new(
                        CoreOp::Jump,
                        LirOperand::None,
                        LirOperand::None,
                        LirOperand::None,
                        Some(label),
                        Line::INTERNAL,
                    ))?;
                }
            } else {
                let terminally_errors = block.insts.last().is_some_and(|inst| {
                    matches!(
                        inst.kind,
                        InstKind::Raise { .. }
                            | InstKind::LoadUndefined(_)
                            | InstKind::Throw(_)
                    )
                });
                self.lower_terminator(
                    block_id,
                    &block.term,
                    pending_safepoint,
                    terminally_errors,
                    next_block,
                )?;
            }
            self.temp_cursor = saved_cursor;
            let end =
                u32::try_from(self.insts.len()).map_err(|_| LowerError::DescriptorOverflow)?;
            if start < end {
                self.block_spans.push(LirBlockSpan {
                    block: block_id,
                    label,
                    start,
                    end,
                });
            }
        }

        // Out-of-line branch edge trampolines recorded for straight-line
        // fallthrough branches.
        let deferred_edges = std::mem::take(&mut self.deferred_branch_edges);
        for (label, target, args) in deferred_edges {
            self.place_label(label)?;
            let saved = self.temp_cursor;
            self.emit_parallel_copies(target, &args)?;
            self.temp_cursor = saved;
            let target_label = self.plan.block_labels[target.index()];
            self.push_inst(LirInst::new(
                CoreOp::Jump,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                Some(target_label),
                Line::INTERNAL,
            ))?;
        }

        // Done/else edge blocks for iteration Next operations. Plans whose
        // else edge has no block arguments branch directly to the else
        // block's label (no trampoline block/JUMP).
        let plans = self.plan.next_plans.clone();
        for plan in &plans {
            if plan.else_args.is_empty() {
                continue;
            }
            self.place_label(plan.done_label)?;
            self.emit_parallel_copies(plan.else_target, &plan.else_args)?;
            let label = self.plan.block_labels[plan.else_target.index()];
            self.push_inst(LirInst::new(
                CoreOp::Jump,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                Some(label),
                Line::INTERNAL,
            ))?;
        }

        // Synthetic handler trampolines: BIND_CAUGHT into the landing block
        // parameter register, then jump to the landing block.
        let handler_plans: Vec<HandlerPlan> = self.plan.handlers.values().copied().collect();
        for plan in &handler_plans {
            self.place_label(plan.trampoline)?;
            let target_index =
                self.add_binding_target(LirBindingTarget::Register(plan.param_reg))?;
            self.push_inst(LirInst::new(
                CoreOp::BindCaught,
                LirOperand::BindingTargetDesc(target_index),
                LirOperand::None,
                LirOperand::None,
                None,
                Line::INTERNAL,
            ))?;
            self.push_inst(LirInst::new(
                CoreOp::Jump,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                Some(plan.landing),
                Line::INTERNAL,
            ))?;
        }

        // Resolve final frame size including cleanup watermarks and scratch
        // temporaries.
        let mut max_registers = self.temp_high.max(self.plan.local_count).max(1);
        let mut cleanup_bounds = Vec::new();
        for cleanup in &self.function.cleanups {
            cleanup_bounds.push((cleanup.base, cleanup.end));
        }
        for inst in &self.insts {
            if matches!(inst.op, CoreOp::ClearTemps) {
                if let (LirOperand::Register(base), LirOperand::Register(end)) = (inst.a, inst.b) {
                    cleanup_bounds.push((base as u32, end as u32));
                }
            }
        }
        for &(base, end) in &cleanup_bounds {
            if base > u16::MAX as u32 || (end != 0 && end > u16::MAX as u32) {
                return Err(LowerError::WatermarkExceedsFrame { base, end });
            }
            if base > max_registers as u32 {
                max_registers = u16::try_from(base).map_err(|_| LowerError::RegisterOverflow)?;
            }
            if end != 0 {
                if end > max_registers as u32 {
                    max_registers = u16::try_from(end).map_err(|_| LowerError::RegisterOverflow)?;
                }
            }
        }
        for inst in &self.insts {
            if inst.op == CoreOp::ForNext {
                if let LirOperand::ForDesc(index) = inst.b {
                    if let Some(desc) = self.for_descs.get(index as usize) {
                        let clear = match desc {
                            ForDesc::IterNext { clear, .. } | ForDesc::RangeNext { clear, .. } => {
                                *clear
                            }
                            _ => None,
                        };
                        if let Some(watermark) = clear {
                            if watermark.base > u16::MAX as u32
                                || (watermark.end != 0 && watermark.end > u16::MAX as u32)
                            {
                                return Err(LowerError::WatermarkExceedsFrame {
                                    base: watermark.base,
                                    end: watermark.end,
                                });
                            }
                            if watermark.base > max_registers as u32 {
                                max_registers = u16::try_from(watermark.base)
                                    .map_err(|_| LowerError::RegisterOverflow)?;
                            }
                            if watermark.end != 0 && watermark.end > max_registers as u32 {
                                max_registers = u16::try_from(watermark.end)
                                    .map_err(|_| LowerError::RegisterOverflow)?;
                            }
                        }
                    }
                }
            }
        }

        // Exception ranges from contiguous protected instructions.
        let mut exception_table = Vec::new();
        let mut cursor = 0usize;
        while cursor < self.protected.len() {
            if let Some(target) = self.protected[cursor] {
                let start = cursor;
                let mut end = cursor + 1;
                while end < self.protected.len() && self.protected[end] == Some(target) {
                    end += 1;
                }
                let plan = self.plan.handlers
                    .get(&target)
                    .ok_or(LowerError::UnsupportedOperation {
                        op: "missing handler plan",
                        line: Line::INTERNAL,
                    })?;
                exception_table.push(LirExceptionHandler {
                    start: u32::try_from(start).map_err(|_| LowerError::DescriptorOverflow)?,
                    end: u32::try_from(end).map_err(|_| LowerError::DescriptorOverflow)?,
                    target: plan.trampoline,
                    action: LirHandlerAction::Catch,
                    try_id: plan.try_id,
                    waterline: max_registers,
                });
                cursor = end;
            } else {
                cursor += 1;
            }
        }

        let try_states: Vec<TryStateMeta> = handler_plans
            .iter()
            .map(|plan| TryStateMeta {
                id: plan.try_id,
                handler: plan.trampoline,
                landing: plan.landing,
                catch_register: plan.param_reg,
                waterline: max_registers,
            })
            .collect();

        let mut labels = Vec::with_capacity(self.plan.labels.len());
        for (index, target) in self.plan.labels.iter().enumerate() {
            let Some(target) = *target else {
                return Err(LowerError::UnplacedLabel(LabelId(index as u32)));
            };
            labels.push(LirLabel {
                id: LabelId(index as u32),
                target,
            });
        }

        let self_slot = infer_self_slot(&self.function);
        let mut locals = self.function.locals;
        if let Some(scratch) = self.plan.copy_scratch_local {
            if locals.len() <= scratch.index() {
                locals.push(LocalDecl {
                    name: "<copy>".into(),
                });
            }
        }

        let awaits = self.await_metas;

        let mut function = LFunction {
            name: self.function.name,
            is_function: self.function.is_function,
            is_async: self.function.is_async,
            return_type_test: self.function.return_type_test,
            flow_line_zero: false,
            repl_result: false,
            params: self.function.param_decls,
            self_slot,
            locals,
            capture_sources: self.function.captures,
            capture_names: self.function.capture_names,
            local_count: self.plan.local_count,
            temp_base: self.plan.temp_base,
            max_registers,
            copy_scratch_local: self.plan.copy_scratch_local,
            constants: self.function.constants,
            names: self.function.names,
            cleanups: self.function.cleanups,
            value_registers: self.plan.value_regs,
            insts: self.insts,
            labels,
            entry: self.plan.block_labels[self.function.entry.index()],
            block_spans: self.block_spans,
            list_descs: self.list_descs,
            map_descs: self.map_descs,
            attr_descs: self.attr_descs,
            index_descs: self.index_descs,
            slice_descs: self.slice_descs,
            format_descs: self.format_descs,
            calls: self.calls,
            methods: self.methods,
            assigns: self.assigns,
            patterns: self.plan.patterns,
            constructs: self.constructs,
            variant_heads: self.variant_heads,
            raises: self.raises,
            binding_targets: self.binding_targets,
            for_descs: self.for_descs,
            finally_descs: self.finally_descs,
            exception_table,
            try_states,
            awaits,
            inline_ranges: self.inline_ranges,
        };
        let facts = crate::opt::PeepholeFacts {
            value_classes: self.function.value_classes,
            captured_locals: self.function.captured_locals,
            scalar_locals: self.plan.scalar_locals,
            forwardable_loads: self.forwardable_loads,
        };
        crate::opt::optimize(&mut function, &facts);
        Ok(function)
    }

    // ---- terminator lowering ---------------------------------------------

    fn lower_terminator(
        &mut self,
        block_id: BlockId,
        term: &Terminator,
        pending_safepoint: Option<(Line, Option<BlockId>)>,
        terminally_errors: bool,
        next_block: Option<BlockId>,
    ) -> Result<(), LowerError> {
        match term {
            Terminator::Jump(target, args) => {
                let target_label = self.plan.block_labels[target.index()];
                self.emit_parallel_copies(*target, args)?;
                if let Some((line, handler)) = pending_safepoint {
                    let jump_start = self.insts.len();
                    self.push_inst(LirInst::new(
                        CoreOp::LoopJump,
                        LirOperand::None,
                        LirOperand::None,
                        LirOperand::None,
                        Some(target_label),
                        line,
                    ))?;
                    if let Some(handler) = handler {
                        for slot in &mut self.protected[jump_start..] {
                            *slot = Some(handler);
                        }
                    }
                    Ok(())
                } else if next_block == Some(*target) {
                    Ok(())
                } else {
                    self.push_inst(LirInst::new(
                        CoreOp::Jump,
                        LirOperand::None,
                        LirOperand::None,
                        LirOperand::None,
                        Some(target_label),
                        Line::INTERNAL,
                    ))?;
                    Ok(())
                }
            }
            Terminator::Branch {
                cond,
                then_target,
                else_target,
            } => {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: self.block_inst_lens[block_id.index()],
                    });
                }
                if let Some(&(param_index, line)) = self.plan.param_bound_branches.get(&block_id) {
                    let bound_arm = self.fresh_label()?;
                    self.push_inst(LirInst::new(
                        CoreOp::JumpIfBound,
                        LirOperand::Param(param_index),
                        LirOperand::None,
                        LirOperand::None,
                        Some(bound_arm),
                        line,
                    ))?;
                    let saved = self.temp_cursor;
                    self.emit_edge_jump(else_target.0, &else_target.1, None)?;
                    self.temp_cursor = saved;
                    self.place_label(bound_arm)?;
                    self.emit_edge_jump(then_target.0, &then_target.1, next_block)?;
                    self.temp_cursor = saved;
                } else {
                    let saved = self.temp_cursor;
                    let cond_reg = self.materialize_reg(*cond, Line::INTERNAL)?;
                    // Preferred layout puts the then block next in the
                    // instruction stream. When the else edge needs no
                    // parameter copies, branch directly to it and let the
                    // true path fall through without an extra JUMP.
                    if next_block == Some(then_target.0) {
                        if else_target.1.is_empty() {
                            let else_label = self.plan.block_labels[else_target.0.index()];
                            self.push_inst(LirInst::new(
                                CoreOp::JumpIfFalse,
                                LirOperand::Register(cond_reg),
                                LirOperand::None,
                                LirOperand::None,
                                Some(else_label),
                                Line::INTERNAL,
                            ))?;
                            self.temp_cursor = saved;
                            self.emit_parallel_copies(then_target.0, &then_target.1)?;
                            self.temp_cursor = saved;
                            return Ok(());
                        }
                        // Out-of-line the else-edge copies and fall through
                        // to the next (then) block without an extra JUMP.
                        let else_trampoline = self.fresh_label()?;
                        self.push_inst(LirInst::new(
                            CoreOp::JumpIfFalse,
                            LirOperand::Register(cond_reg),
                            LirOperand::None,
                            LirOperand::None,
                            Some(else_trampoline),
                            Line::INTERNAL,
                        ))?;
                        self.temp_cursor = saved;
                        self.emit_parallel_copies(then_target.0, &then_target.1)?;
                        self.temp_cursor = saved;
                        self.deferred_branch_edges.push((
                            else_trampoline,
                            else_target.0,
                            else_target.1.clone(),
                        ));
                        return Ok(());
                    }
                    let else_arm = self.fresh_label()?;
                    self.push_inst(LirInst::new(
                        CoreOp::JumpIfFalse,
                        LirOperand::Register(cond_reg),
                        LirOperand::None,
                        LirOperand::None,
                        Some(else_arm),
                        Line::INTERNAL,
                    ))?;
                    self.temp_cursor = saved;
                    self.emit_edge_jump(then_target.0, &then_target.1, None)?;
                    self.temp_cursor = saved;
                    self.place_label(else_arm)?;
                    self.emit_edge_jump(else_target.0, &else_target.1, next_block)?;
                    self.temp_cursor = saved;
                }
                Ok(())
            }
            Terminator::Switch {
                scrutinee,
                cases,
                default,
            } => {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: self.block_inst_lens[block_id.index()],
                    });
                }
                let saved = self.temp_cursor;
                let scrutinee_reg = self.materialize_reg(*scrutinee, Line::INTERNAL)?;
                let after_scrutinee = self.temp_cursor;
                for case in cases {
                    self.temp_cursor = after_scrutinee;
                    let value_reg = self.materialize_reg(case.value, Line::INTERNAL)?;
                    let cond_reg = self.alloc_scratch()?;
                    self.push_inst(LirInst::new(
                        CoreOp::Eq,
                        LirOperand::Register(cond_reg),
                        LirOperand::Register(scrutinee_reg),
                        LirOperand::Register(value_reg),
                        None,
                        Line::INTERNAL,
                    ))?;
                    let skip = self.fresh_label()?;
                    self.push_inst(LirInst::new(
                        CoreOp::JumpIfFalse,
                        LirOperand::Register(cond_reg),
                        LirOperand::None,
                        LirOperand::None,
                        Some(skip),
                        Line::INTERNAL,
                    ))?;
                    self.temp_cursor = after_scrutinee;
                    self.emit_edge_jump(case.target, &case.args, None)?;
                    self.temp_cursor = after_scrutinee;
                    self.place_label(skip)?;
                }
                self.temp_cursor = after_scrutinee;
                self.emit_edge_jump(default.0, &default.1, next_block)?;
                self.temp_cursor = saved;
                Ok(())
            }
            Terminator::Return(value) => {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: self.block_inst_lens[block_id.index()],
                    });
                }
                match value {
                    Some(operand) => {
                        let saved = self.temp_cursor;
                        let reg = self.materialize_reg(*operand, Line::INTERNAL)?;
                        self.push_inst(LirInst::new(
                            CoreOp::Return,
                            LirOperand::Register(reg),
                            LirOperand::None,
                            LirOperand::None,
                            None,
                            Line::INTERNAL,
                        ))?;
                        self.temp_cursor = saved;
                    }
                    None => self.push_inst(LirInst::new(
                        CoreOp::ReturnNone,
                        LirOperand::None,
                        LirOperand::None,
                        LirOperand::None,
                        None,
                        Line::INTERNAL,
                    ))?,
                }
                Ok(())
            }
            Terminator::Flow { kind, line } => {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: self.block_inst_lens[block_id.index()],
                    });
                }
                let op = match kind {
                    FlowKind::Break => CoreOp::FlowBreak,
                    FlowKind::Continue => CoreOp::FlowContinue,
                    FlowKind::Return => CoreOp::FlowReturn,
                };
                self.push_inst(LirInst::new(
                    op,
                    LirOperand::None,
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    *line,
                ))?;
                Ok(())
            }
            Terminator::Throw { value, line } => {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: self.block_inst_lens[block_id.index()],
                    });
                }
                let saved = self.temp_cursor;
                let reg = self.materialize_reg(*value, *line)?;
                self.push_inst(LirInst::new(
                    CoreOp::Throw,
                    LirOperand::Register(reg),
                    LirOperand::None,
                    LirOperand::None,
                    None,
                    *line,
                ))?;
                self.temp_cursor = saved;
                Ok(())
            }
            Terminator::Await {
                task,
                resume,
                error_edge,
                line,
            } => {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: self.block_inst_lens[block_id.index()],
                    });
                }
                let saved = self.temp_cursor;
                let task_reg = self.materialize_reg(*task, *line)?;
                let result_reg = self.reg(resume.1)?;
                let await_label =
                    *self.plan.await_labels
                        .get(&block_id)
                        .ok_or(LowerError::UnsupportedOperation {
                            op: "await label missing",
                            line: *line,
                        })?;
                self.place_label(await_label)?;
                let protected_start = self.insts.len();
                self.push_inst(LirInst::new(
                    CoreOp::Await,
                    LirOperand::Register(result_reg),
                    LirOperand::Register(task_reg),
                    LirOperand::None,
                    None,
                    *line,
                ))?;
                self.protected[protected_start] = *error_edge;
                let resume_label = self.plan.block_labels[resume.0.index()];
                self.push_inst(LirInst::new(
                    CoreOp::Jump,
                    LirOperand::None,
                    LirOperand::None,
                    LirOperand::None,
                    Some(resume_label),
                    Line::INTERNAL,
                ))?;
                self.temp_cursor = saved;
                let (error_handler, error_try_id) = match error_edge {
                    Some(target) => {
                        let plan = self.plan.handlers.get(target).ok_or_else(|| {
                            LowerError::UnsupportedOperation {
                                op: "await error handler missing",
                                line: *line,
                            }
                        })?;
                        (Some(plan.trampoline), Some(plan.try_id))
                    }
                    None => (None, None),
                };
                self.await_metas.push(AwaitMeta {
                    await_label,
                    resume: resume_label,
                    result_register: result_reg,
                    task_register: task_reg,
                    error_handler,
                    error_try_id,
                    line: *line,
                    spilled_slots: self.plan.await_spills
                        .get(&block_id)
                        .cloned()
                        .unwrap_or_default(),
                });
                Ok(())
            }
            Terminator::Unreachable => {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: self.block_inst_lens[block_id.index()],
                    });
                }
                if !terminally_errors {
                    return Err(LowerError::UnsupportedUnreachableBlock { block: block_id });
                }
                Ok(())
            }
        }
    }

    // ---- instruction lowering --------------------------------------------

}

// ---- helpers ---------------------------------------------------------------




