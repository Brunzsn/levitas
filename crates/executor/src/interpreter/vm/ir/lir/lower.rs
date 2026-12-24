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
use crate::interpreter::vm::bytecode::core_isa::CoreOp;
use crate::interpreter::vm::ir::ssa::{Block, CFunction, FlowKind, Inst, InstKind, Terminator};
use levitas_core::ops::{BinaryOp, UnaryOp};
use levitas_core::value::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

/// Explicit failure while lowering SSA to LIR. Lowering never guesses or
/// silently drops an operation it cannot represent faithfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LowerError {
    /// The input SSA function did not pass the committed SSA verifier.
    SsaVerificationFailed(Vec<super::super::ssa::VerifyError>),
    /// A value-producing SSA operand has no allocated register.
    MissingValueRegister(ValueId),
    /// A local slot id is outside `locals`.
    LocalOutOfRange(LocalId),
    /// A constant id is outside `constants`.
    ConstantOutOfRange(ConstId),
    /// A name id is outside `names`.
    NameOutOfRange(NameId),
    /// A pattern id is outside `patterns`.
    PatternOutOfRange(PatternId),
    /// A cleanup id is outside `cleanups`.
    CleanupOutOfRange(CleanupId),
    /// Too many registers/locals for the `u16` frame slot space.
    RegisterOverflow,
    /// Too many try states for the `u16` try-state id space.
    TryIdOverflow,
    /// A `Drop` of a constant operand cannot be represented.
    UnsupportedDropOperand {
        line: Line,
    },
    /// An SSA operation that has no faithful core-ISA/LIR representation.
    UnsupportedOperation {
        op: &'static str,
        line: Line,
    },
    /// Binary `and`/`or` or unary `await` should already be lowered by HIR
    /// normalization/the SSA builder.
    UnsupportedBinaryOp {
        op: BinaryOp,
        line: Line,
    },
    UnsupportedUnaryOp {
        op: UnaryOp,
        line: Line,
    },
    /// `ParamBound` results are only representable when used directly as the
    /// enclosing `Branch` condition (lowered to `JUMP_IF_BOUND`).
    UnsupportedParamBoundUse {
        value: ValueId,
        block: BlockId,
    },
    /// `Safepoint` is only representable immediately before a `Jump`
    /// backedge (lowered to `LOOP_JUMP`).
    UnsupportedSafepointPlacement {
        block: BlockId,
        index: usize,
    },
    /// A `StoreSlot` into the hidden iteration-state local was not the
    /// expected clear-to-none operation.
    UnsupportedIterStateStore {
        slot: LocalId,
    },
    /// A `void`/`non-writable` slot cannot be stored.
    UnsupportedStoreTarget {
        slot: SlotRef,
    },
    /// `IterNext` references an iteration slot that had no `IterPrepare`.
    UnresolvedIterStateSlot {
        slot: LocalId,
    },
    /// A `RangeNext` state value could not be tied to a `RangePrepare`.
    UnresolvedRangeLoop {
        block: BlockId,
        value: ValueId,
    },
    /// The iteration op is not in the immediate pre-branch shape produced by
    /// the committed SSA builder, or its `has_next` result escapes.
    UnsupportedIterationShape {
        block: BlockId,
        reason: &'static str,
    },
    /// An `Unreachable` terminator followed instructions that do not
    /// unconditionally error.
    UnsupportedUnreachableBlock {
        block: BlockId,
    },
    /// The copy scratch local was required but not reserved (internal
    /// consistency guard).
    MissingCopyScratch,
    /// A descriptor table or label index overflowed its `u32`/id space.
    DescriptorOverflow,
    /// A cleanup/clear watermark references a register beyond the `u16`
    /// frame space.
    WatermarkExceedsFrame {
        base: u32,
        end: u32,
    },
    /// A synthetic label was never placed.
    UnplacedLabel(LabelId),
    /// Two placements of the same synthetic label.
    DuplicateLabelPlacement(LabelId),
    /// A parallel copy targeted the same frame register twice.
    DuplicateCopyDestination(Register),
    /// Block-parameter arity mismatch (SSA verifier normally catches this).
    BlockParamArityMismatch {
        block: BlockId,
        target: BlockId,
        expected: usize,
        found: usize,
    },
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SsaVerificationFailed(errors) => {
                write!(f, "SSA verification failed with {} error(s)", errors.len())
            }
            Self::MissingValueRegister(value) => {
                write!(f, "SSA value {} has no allocated register", value.0)
            }
            Self::LocalOutOfRange(id) => write!(f, "local {:?} is out of range", id),
            Self::ConstantOutOfRange(id) => write!(f, "constant {:?} is out of range", id),
            Self::NameOutOfRange(id) => write!(f, "name {:?} is out of range", id),
            Self::PatternOutOfRange(id) => write!(f, "pattern {:?} is out of range", id),
            Self::CleanupOutOfRange(id) => write!(f, "cleanup {:?} is out of range", id),
            Self::RegisterOverflow => write!(f, "frame register space overflowed"),
            Self::TryIdOverflow => write!(f, "try-state id space overflowed"),
            Self::UnsupportedDropOperand { line } => {
                write!(f, "cannot drop a constant operand at line {}", line.get())
            }
            Self::UnsupportedOperation { op, line } => {
                write!(
                    f,
                    "SSA operation '{op}' at line {} has no faithful LIR lowering",
                    line.get()
                )
            }
            Self::UnsupportedBinaryOp { op, line } => {
                write!(
                    f,
                    "binary operator {op:?} at line {} cannot lower to one core op",
                    line.get()
                )
            }
            Self::UnsupportedUnaryOp { op, line } => {
                write!(
                    f,
                    "unary operator {op:?} at line {} cannot lower to a core op",
                    line.get()
                )
            }
            Self::UnsupportedParamBoundUse { value, block } => {
                write!(
                    f,
                    "ParamBound result {} in block {} is not used directly as its Branch condition",
                    value.0, block.0
                )
            }
            Self::UnsupportedSafepointPlacement { block, index } => {
                write!(
                    f,
                    "Safepoint at block {} index {} is not immediately before a Jump backedge",
                    block.0, index
                )
            }
            Self::UnsupportedIterStateStore { slot } => {
                write!(f, "unsupported store into iteration-state local {}", slot.0)
            }
            Self::UnsupportedStoreTarget { slot } => {
                write!(f, "cannot store to non-writable slot {slot:?}")
            }
            Self::UnresolvedIterStateSlot { slot } => {
                write!(
                    f,
                    "IterNext references iteration slot {} without IterPrepare",
                    slot.0
                )
            }
            Self::UnresolvedRangeLoop { block, value } => {
                write!(
                    f,
                    "RangeNext state value {} in block {} has no matching RangePrepare",
                    value.0, block.0
                )
            }
            Self::UnsupportedIterationShape { block, reason } => {
                write!(
                    f,
                    "iteration shape in block {} is unsupported: {reason}",
                    block.0
                )
            }
            Self::UnsupportedUnreachableBlock { block } => {
                write!(
                    f,
                    "unreachable terminator in block {} follows non-erroring code",
                    block.0
                )
            }
            Self::MissingCopyScratch => write!(f, "copy scratch local was not reserved"),
            Self::DescriptorOverflow => write!(f, "descriptor side table overflowed"),
            Self::WatermarkExceedsFrame { base, end } => {
                write!(
                    f,
                    "cleanup watermark {base}..{end} exceeds the frame register space"
                )
            }
            Self::UnplacedLabel(label) => write!(f, "label {:?} was never placed", label),
            Self::DuplicateLabelPlacement(label) => {
                write!(f, "label {:?} was placed more than once", label)
            }
            Self::DuplicateCopyDestination(reg) => {
                write!(f, "parallel copy targets register {reg} more than once")
            }
            Self::BlockParamArityMismatch {
                block,
                target,
                expected,
                found,
            } => write!(
                f,
                "block {} edge to {} passes {found} args, expected {expected}",
                block.0, target.0
            ),
        }
    }
}

impl std::error::Error for LowerError {}

/// Lower one verified SSA function to LIR.
pub fn lower_function(function: &CFunction) -> Result<LFunction, LowerError> {
    super::super::ssa::verify_function(function).map_err(LowerError::SsaVerificationFailed)?;
    Lowerer::new(function.clone())?.run()
}

/// Lower an SSA function that was already verified by the caller, consuming
/// it so SSA blocks and metadata can be moved instead of cloned.
pub(crate) fn lower_function_owned_verified(
    function: CFunction,
) -> Result<LFunction, LowerError> {
    Lowerer::new(function)?.run()
}

/// Lower a sequence of verified SSA functions in order.
pub fn lower_functions(functions: &[CFunction]) -> Result<Vec<LFunction>, LowerError> {
    functions.iter().map(lower_function).collect()
}

// ---- operand traversal helpers ---------------------------------------------

fn visit_pattern_operands(pattern: &Pattern, visit: &mut impl FnMut(Operand)) {
    match pattern {
        Pattern::Wildcard | Pattern::Bind(_) | Pattern::Literal(_) => {}
        Pattern::List(items) => {
            for item in items {
                visit_pattern_operands(item, visit);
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
                visit_pattern_operands(field, visit);
            }
        }
    }
}

fn visit_pattern_id_operands(
    kind: &InstKind,
    patterns: &[Pattern],
    visit: &mut impl FnMut(Operand),
) {
    let id = match kind {
        InstKind::TestPattern { pattern, .. } | InstKind::BindPattern { pattern, .. } => *pattern,
        _ => return,
    };
    if let Some(pattern) = patterns.get(id.index()) {
        visit_pattern_operands(pattern, visit);
    }
}

fn visit_place_operands(place: &Place, visit: &mut impl FnMut(Operand)) {
    for segment in &place.segments {
        if let PlaceSegment::Index(operand) = segment {
            visit(*operand);
        }
    }
}

fn visit_slice_operands(bounds: &SliceBounds, visit: &mut impl FnMut(Operand)) {
    for operand in [bounds.start, bounds.stop, bounds.step]
        .into_iter()
        .flatten()
    {
        visit(operand);
    }
}

fn visit_inst_operands(kind: &InstKind, visit: &mut impl FnMut(Operand)) {
    match kind {
        InstKind::Const(_)
        | InstKind::ParamBound(_)
        | InstKind::LoadSlot(_)
        | InstKind::MakeClosure(_)
        | InstKind::IterNext { .. }
        | InstKind::CleanupPoint(_)
        | InstKind::ClearRange { .. }
        | InstKind::Raise { .. }
        | InstKind::LoadUndefined(_)
        | InstKind::Safepoint
        | InstKind::SafepointWaived => {}
        InstKind::Clone(value)
        | InstKind::Truthy(value)
        | InstKind::Guard(value)
        | InstKind::CheckConstructHead(value)
        | InstKind::ValidateMapKey(value)
        | InstKind::ValidateEnumerate(value)
        | InstKind::TestPattern { value, .. }
        | InstKind::ResolveVariantHead { head: value, .. }
        | InstKind::NoMatch(value) => visit(*value),
        InstKind::Drop(value)
        | InstKind::StoreSlot { value, .. }
        | InstKind::BindPattern { value, .. }
        | InstKind::RangeNext { state: value } => visit(*value),
        InstKind::Unary { value, .. } => visit(*value),
        InstKind::Binary { lhs, rhs, .. } => {
            visit(*lhs);
            visit(*rhs);
        }
        InstKind::Index { base, key } => {
            visit(*base);
            visit(*key);
        }
        InstKind::GetAttr { base, .. } => visit(*base),
        InstKind::Slice { base, bounds } => {
            visit(*base);
            visit_slice_operands(bounds, visit);
        }
        InstKind::Format(parts) => {
            for part in parts {
                if let FormatPart::Value(operand) = part {
                    visit(*operand);
                }
            }
        }
        InstKind::MakeList(elems) => {
            for elem in elems {
                visit(*elem);
            }
        }
        InstKind::MakeMap(pairs) => {
            for (key, value) in pairs {
                visit(*key);
                visit(*value);
            }
        }
        InstKind::PrepareConstructHead { head, .. } => visit(*head),
        InstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(value) => visit(*value),
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    visit(*head);
                    visit(*variant_selected);
                }
            }
            for (_, value) in fields {
                visit(*value);
            }
        }
        InstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            visit(*callee);
            for arg in args {
                visit(*arg);
            }
            for (_, value) in kwargs {
                visit(*value);
            }
        }
        InstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(value) => visit(*value),
                MethodReceiver::Place(place) => visit_place_operands(place, visit),
            }
            for arg in args {
                visit(*arg);
            }
            for (_, value) in kwargs {
                visit(*value);
            }
        }
        InstKind::AssignPlace { place, value, .. } => {
            visit_place_operands(place, visit);
            visit(*value);
        }
        InstKind::RangePrepare { start, stop, step } => {
            visit(*start);
            visit(*stop);
            if let Some(step) = step {
                visit(*step);
            }
        }
        InstKind::IterPrepare { iter, .. } => visit(*iter),
        InstKind::Throw(value) => visit(*value),
    }
}

fn visit_terminator_operands(term: &Terminator, visit: &mut impl FnMut(Operand)) {
    match term {
        Terminator::Jump(_, args) => {
            for arg in args {
                visit(*arg);
            }
        }
        Terminator::Branch {
            cond,
            then_target,
            else_target,
        } => {
            visit(*cond);
            for arg in &then_target.1 {
                visit(*arg);
            }
            for arg in &else_target.1 {
                visit(*arg);
            }
        }
        Terminator::Switch {
            scrutinee,
            cases,
            default,
        } => {
            visit(*scrutinee);
            for case in cases {
                visit(case.value);
                for arg in &case.args {
                    visit(*arg);
                }
            }
            for arg in &default.1 {
                visit(*arg);
            }
        }
        Terminator::Return(Some(value)) => visit(*value),
        Terminator::Return(None) | Terminator::Flow { .. } | Terminator::Unreachable => {}
        Terminator::Throw { value, .. } => visit(*value),
        Terminator::Await { task, .. } => visit(*task),
    }
}

// ---- prepass data ------------------------------------------------------------

#[derive(Debug, Clone)]
struct ParamBoundInfo {
    block: BlockId,
    index: u16,
    line: Line,
    uses: usize,
    branch_condition: bool,
}

#[derive(Debug, Clone)]
struct NextPlan {
    base: Register,
    item: Register,
    next_state: Option<Register>,
    done_label: LabelId,
    then_target: BlockId,
    then_args: Vec<Operand>,
    else_target: BlockId,
    else_args: Vec<Operand>,
    range_next: bool,
}

#[derive(Debug, Clone, Copy)]
struct HandlerPlan {
    try_id: LirTryId,
    trampoline: LabelId,
    landing: LabelId,
    param_reg: Register,
    landing_block: BlockId,
}

#[derive(Debug, Clone, Copy)]
struct CopyAction {
    dest: Register,
    src: LirValue,
}

struct Lowerer {
    function: CFunction,
    block_params: Vec<Vec<ValueId>>,
    block_inst_lens: Vec<usize>,
    value_regs: HashMap<ValueId, Register>,
    local_count: Register,
    temp_base: Register,
    copy_scratch_local: Option<LocalId>,
    scratch_base: Register,
    temp_cursor: Register,
    temp_high: Register,
    block_labels: Vec<LabelId>,
    labels: Vec<Option<u32>>,
    insts: Vec<LirInst>,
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
    patterns: Vec<PatternDesc>,
    constructs: Vec<ConstructDesc>,
    variant_heads: Vec<VariantHeadDesc>,
    raises: Vec<RaiseDesc>,
    binding_targets: Vec<LirBindingTarget>,
    for_descs: Vec<ForDesc>,
    finally_descs: Vec<FinallyDesc>,
    inline_ranges: Vec<InlineCleanupRange>,
    // plans
    param_bounds: HashMap<ValueId, ParamBoundInfo>,
    param_bound_branches: HashMap<BlockId, (u16, Line)>,
    iter_loop_bases: HashMap<LocalId, Register>,
    range_loop_bases: HashMap<ValueId, Register>,
    range_next_bases: HashMap<(BlockId, usize), Register>,
    next_plans: Vec<NextPlan>,
    block_next_plan: HashMap<BlockId, usize>,
    handlers: BTreeMap<BlockId, HandlerPlan>,
    await_labels: HashMap<BlockId, LabelId>,
    await_spills: HashMap<BlockId, Vec<Register>>,
    await_metas: Vec<AwaitMeta>,
    pending_cleanup_start: Option<(u32, CleanupId)>,
}

impl Lowerer {
    fn new(function: CFunction) -> Result<Self, LowerError> {
        if function.entry.index() >= function.blocks.len() {
            // SSA verification should have caught this; render it explicitly.
            return Err(LowerError::SsaVerificationFailed(vec![
                super::super::ssa::VerifyError::EntryBlockOutOfRange(function.entry),
            ]));
        }
        let entry_params = function.blocks[function.entry.index()].params.clone();
        let block_params: Vec<Vec<ValueId>> = Vec::new();
        let block_inst_lens: Vec<usize> = Vec::new();

        // Entry block parameters are lexical parameter slots when possible.
        let mut value_regs: HashMap<ValueId, Register> = HashMap::new();
        let mut used_local_slots: BTreeSet<u16> = BTreeSet::new();
        let mut entry_param_locals: HashMap<ValueId, LocalId> = HashMap::new();
        for (index, &value) in entry_params.iter().enumerate() {
            let Some(decl) = function.param_decls.get(index) else {
                continue;
            };
            if decl.local.index() < function.locals.len() && used_local_slots.insert(decl.local.0) {
                value_regs.insert(value, decl.local.0);
                entry_param_locals.insert(value, decl.local);
            }
        }

        // Reserve the copy-scratch local only when lowering needs a
        // non-destructive register copy.
        let mut need_scratch = false;
        for block in &function.blocks {
            for inst in &block.insts {
                match &inst.kind {
                    InstKind::Clone(Operand::Value(value))
                        if !entry_param_locals.contains_key(value) =>
                    {
                        need_scratch = true;
                    }
                    InstKind::IterPrepare {
                        iter: Operand::Value(value),
                        ..
                    } if !entry_param_locals.contains_key(value)
                        && function
                            .value_class(*value)
                            .is_none_or(|class| !class.is_linear()) =>
                    {
                        need_scratch = true;
                    }
                    _ => {}
                }
            }
            let mut check_edge_args = |args: &[Operand]| {
                let mut counts: HashMap<ValueId, usize> = HashMap::new();
                for arg in args {
                    if let Operand::Value(value) = arg {
                        if !entry_param_locals.contains_key(value) {
                            *counts.entry(*value).or_insert(0) += 1;
                        }
                    }
                }
                if counts.values().any(|&count| count > 1) {
                    need_scratch = true;
                }
            };
            match &block.term {
                Terminator::Jump(_, args) => check_edge_args(args),
                Terminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    check_edge_args(&then_target.1);
                    check_edge_args(&else_target.1);
                }
                Terminator::Switch { cases, default, .. } => {
                    for case in cases {
                        check_edge_args(&case.args);
                    }
                    check_edge_args(&default.1);
                }
                Terminator::Return(_)
                | Terminator::Flow { .. }
                | Terminator::Throw { .. }
                | Terminator::Await { .. }
                | Terminator::Unreachable => {}
            }
        }

        let local_count_u32 = function.locals.len() as u32 + u32::from(need_scratch);
        let local_count =
            u16::try_from(local_count_u32).map_err(|_| LowerError::RegisterOverflow)?;
        let copy_scratch_local = need_scratch.then(|| LocalId(function.locals.len() as u16));

        // Assign one deterministic frame temp register per remaining defined
        // SSA value (ValueId order). Dense seen bits avoid a node allocation
        // per SSA value.
        let mut max_defined: Option<u32> = None;
        for block in &function.blocks {
            for &value in &block.params {
                max_defined = Some(max_defined.map_or(value.0, |max| max.max(value.0)));
            }
            for inst in &block.insts {
                for &value in &inst.results {
                    max_defined = Some(max_defined.map_or(value.0, |max| max.max(value.0)));
                }
            }
        }
        let mut defined_values = vec![false; max_defined.map_or(0, |max| max as usize + 1)];
        for block in &function.blocks {
            for &value in &block.params {
                defined_values[value.index()] = true;
            }
            for inst in &block.insts {
                for &value in &inst.results {
                    defined_values[value.index()] = true;
                }
            }
        }
        let mut next_register = local_count;
        for (index, is_defined) in defined_values.iter().enumerate() {
            if !*is_defined {
                continue;
            }
            let value = ValueId(index as u32);
            if value_regs.contains_key(&value) {
                continue;
            }
            if next_register == u16::MAX {
                return Err(LowerError::RegisterOverflow);
            }
            value_regs.insert(value, next_register);
            next_register += 1;
        }

        // Loop block allocation (4 consecutive registers per iteration loop).
        let mut iter_loop_bases: HashMap<LocalId, Register> = HashMap::new();
        let mut range_loop_bases: HashMap<ValueId, Register> = HashMap::new();
        let mut range_state_locals: HashMap<LocalId, Register> = HashMap::new();
        let mut range_next_bases: HashMap<(BlockId, usize), Register> = HashMap::new();

        for block in &function.blocks {
            for inst in &block.insts {
                if let InstKind::IterPrepare { slot, .. } = &inst.kind {
                    if !iter_loop_bases.contains_key(slot) {
                        let base = alloc_fixed_block(&mut next_register)?;
                        iter_loop_bases.insert(*slot, base);
                    }
                }
            }
        }
        let mut value_def_kind: HashMap<ValueId, (BlockId, usize)> = HashMap::new();
        for (bi, block) in function.blocks.iter().enumerate() {
            for (ii, inst) in block.insts.iter().enumerate() {
                for &result in &inst.results {
                    value_def_kind.insert(result, (BlockId(bi as u32), ii));
                }
            }
        }
        for block in &function.blocks {
            for inst in &block.insts {
                if let InstKind::RangePrepare { .. } = &inst.kind {
                    let base = alloc_fixed_block(&mut next_register)?;
                    if let Some(&result) = inst.results.first() {
                        range_loop_bases.insert(result, base);
                    }
                }
            }
        }
        for block in &function.blocks {
            for inst in &block.insts {
                if let InstKind::StoreSlot {
                    slot: SlotRef::Local(local),
                    value: Operand::Value(value),
                } = &inst.kind
                {
                    if let Some(&base) = range_loop_bases.get(value) {
                        range_state_locals.insert(*local, base);
                    }
                }
            }
        }
        for (bi, block) in function.blocks.iter().enumerate() {
            let block_id = BlockId(bi as u32);
            for (ii, inst) in block.insts.iter().enumerate() {
                match &inst.kind {
                    InstKind::IterPrepare { slot, .. } => {
                        if !iter_loop_bases.contains_key(slot) {
                            return Err(LowerError::UnresolvedIterStateSlot { slot: *slot });
                        }
                    }
                    InstKind::IterNext { slot } => {
                        if !iter_loop_bases.contains_key(slot) {
                            return Err(LowerError::UnresolvedIterStateSlot { slot: *slot });
                        }
                    }
                    InstKind::RangeNext { state } => {
                        let Operand::Value(value) = *state else {
                            return Err(LowerError::UnresolvedRangeLoop {
                                block: block_id,
                                value: ValueId(0),
                            });
                        };
                        let base = if let Some(&base) = range_loop_bases.get(&value) {
                            base
                        } else if let Some(&(def_block, def_index)) = value_def_kind.get(&value) {
                            let def_inst = &function.blocks[def_block.index()].insts[def_index];
                            match &def_inst.kind {
                                InstKind::LoadSlot(SlotRef::Local(local)) => {
                                    match range_state_locals.get(local) {
                                        Some(&base) => base,
                                        None => {
                                            return Err(LowerError::UnresolvedRangeLoop {
                                                block: block_id,
                                                value,
                                            });
                                        }
                                    }
                                }
                                _ => {
                                    return Err(LowerError::UnresolvedRangeLoop {
                                        block: block_id,
                                        value,
                                    });
                                }
                            }
                        } else {
                            return Err(LowerError::UnresolvedRangeLoop {
                                block: block_id,
                                value,
                            });
                        };
                        range_next_bases.insert((block_id, ii), base);
                    }
                    _ => {}
                }
            }
        }

        let fixed_max = next_register;
        let temp_base = local_count;

        // Labels for SSA blocks and return/branch targets.
        let mut labels: Vec<Option<u32>> = Vec::new();
        let mut block_labels = Vec::with_capacity(function.blocks.len());
        for _ in &function.blocks {
            block_labels.push(new_label(&mut labels)?);
        }

        // Collect exception handler targets (inst error edges + await error
        // edges) and allocate try-state ids/trampoline labels in BlockId order.
        let mut error_targets: BTreeSet<BlockId> = BTreeSet::new();
        for block in &function.blocks {
            for inst in &block.insts {
                if let Some(target) = inst.error_edge {
                    error_targets.insert(target);
                }
            }
            if let Terminator::Await { error_edge, .. } = &block.term {
                if let Some(target) = error_edge {
                    error_targets.insert(*target);
                }
            }
        }
        let mut handlers = BTreeMap::new();
        for (order, target) in error_targets.into_iter().enumerate() {
            let try_id_u16 = u16::try_from(order).map_err(|_| LowerError::TryIdOverflow)?;
            let try_id = LirTryId(try_id_u16);
            let Some(target_block) = function.blocks.get(target.index()) else {
                return Err(LowerError::SsaVerificationFailed(vec![
                    super::super::ssa::VerifyError::InvalidErrorEdgeTarget {
                        block: BlockId(0),
                        target,
                    },
                ]));
            };
            if target_block.params.len() != 1 {
                return Err(LowerError::BlockParamArityMismatch {
                    block: BlockId(0),
                    target,
                    expected: 1,
                    found: target_block.params.len(),
                });
            }
            let param_value = target_block.params[0];
            let param_reg = *value_regs
                .get(&param_value)
                .ok_or(LowerError::MissingValueRegister(param_value))?;
            let trampoline = new_label(&mut labels)?;
            let landing = block_labels[target.index()];
            handlers.insert(
                target,
                HandlerPlan {
                    try_id,
                    trampoline,
                    landing,
                    param_reg,
                    landing_block: target,
                },
            );
        }

        // Await labels and spill metadata.
        let mut await_labels = HashMap::new();
        let mut await_spills = HashMap::new();
        let has_await = function
            .blocks
            .iter()
            .any(|block| matches!(block.term, Terminator::Await { .. }));
        let live_in = if has_await {
            compute_live_in(&function)
        } else {
            Vec::new()
        };
        for (bi, block) in function.blocks.iter().enumerate() {
            let block_id = BlockId(bi as u32);
            if let Terminator::Await {
                resume, error_edge, ..
            } = &block.term
            {
                let label = new_label(&mut labels)?;
                await_labels.insert(block_id, label);
                let mut live = live_in.get(resume.0.index()).cloned().unwrap_or_default();
                if let Some(target) = error_edge {
                    live.extend(live_in.get(target.index()).into_iter().flatten().copied());
                }
                let mut slots: BTreeSet<Register> = BTreeSet::new();
                for value in live {
                    let class = function.value_class(value).unwrap_or(ValueClass::Scalar);
                    if class.is_linear() {
                        if let Some(&reg) = value_regs.get(&value) {
                            slots.insert(reg);
                        }
                    }
                }
                await_spills.insert(block_id, slots.into_iter().collect());
            }
        }

        // ParamBound use analysis.
        let mut use_counts: HashMap<ValueId, usize> = HashMap::new();
        for block in &function.blocks {
            for inst in &block.insts {
                visit_inst_operands(&inst.kind, &mut |operand| {
                    if let Operand::Value(value) = operand {
                        *use_counts.entry(value).or_insert(0) += 1;
                    }
                });
                visit_pattern_id_operands(&inst.kind, &function.patterns, &mut |operand| {
                    if let Operand::Value(value) = operand {
                        *use_counts.entry(value).or_insert(0) += 1;
                    }
                });
            }
            visit_terminator_operands(&block.term, &mut |operand| {
                if let Operand::Value(value) = operand {
                    *use_counts.entry(value).or_insert(0) += 1;
                }
            });
        }
        let mut param_bounds: HashMap<ValueId, ParamBoundInfo> = HashMap::new();
        for (bi, block) in function.blocks.iter().enumerate() {
            let block_id = BlockId(bi as u32);
            for inst in &block.insts {
                if let InstKind::ParamBound(index) = inst.kind {
                    let Some(&value) = inst.results.first() else {
                        continue;
                    };
                    let uses = use_counts.get(&value).copied().unwrap_or(0);
                    let branch_condition = matches!(
                        &block.term,
                        Terminator::Branch {
                            cond: Operand::Value(cond),
                            ..
                        } if *cond == value
                    );
                    let info = ParamBoundInfo {
                        block: block_id,
                        index,
                        line: inst.line,
                        uses,
                        branch_condition,
                    };
                    if uses > 0 && !(uses == 1 && branch_condition) {
                        return Err(LowerError::UnsupportedParamBoundUse {
                            value,
                            block: block_id,
                        });
                    }
                    param_bounds.insert(value, info);
                }
            }
        }
        let mut param_bound_branches = HashMap::new();
        for info in param_bounds.values() {
            if info.uses == 1 && info.branch_condition {
                param_bound_branches.insert(info.block, (info.index, info.line));
            }
        }

        // Iteration branch plans: IterNext/RangeNext must be the final
        // instruction of a block whose terminator branches on has_next.
        let mut next_plans: Vec<NextPlan> = Vec::new();
        let mut block_next_plan: HashMap<BlockId, usize> = HashMap::new();
        for (bi, block) in function.blocks.iter().enumerate() {
            let block_id = BlockId(bi as u32);
            let Some(last_index) = block.insts.len().checked_sub(1) else {
                continue;
            };
            let inst = &block.insts[last_index];
            let is_iter_next = matches!(inst.kind, InstKind::IterNext { .. });
            let is_range_next = matches!(inst.kind, InstKind::RangeNext { .. });
            if !is_iter_next && !is_range_next {
                continue;
            }
            let (item_value, has_next_value, next_state_value) = match &inst.kind {
                InstKind::IterNext { .. } => {
                    if inst.results.len() != 2 {
                        return Err(LowerError::UnsupportedIterationShape {
                            block: block_id,
                            reason: "IterNext needs item and has_next results",
                        });
                    }
                    (inst.results[0], inst.results[1], None)
                }
                InstKind::RangeNext { .. } => {
                    if inst.results.len() != 3 {
                        return Err(LowerError::UnsupportedIterationShape {
                            block: block_id,
                            reason: "RangeNext needs item, has_next and next_state results",
                        });
                    }
                    (inst.results[0], inst.results[1], Some(inst.results[2]))
                }
                _ => unreachable!(),
            };
            let (has_next_uses, branch_shape) = {
                let mut uses = 0usize;
                for other in &function.blocks {
                    for other_inst in &other.insts {
                        visit_inst_operands(&other_inst.kind, &mut |operand| {
                            if operand == Operand::Value(has_next_value) {
                                uses += 1;
                            }
                        });
                        visit_pattern_id_operands(
                            &other_inst.kind,
                            &function.patterns,
                            &mut |operand| {
                                if operand == Operand::Value(has_next_value) {
                                    uses += 1;
                                }
                            },
                        );
                    }
                    visit_terminator_operands(&other.term, &mut |operand| {
                        if operand == Operand::Value(has_next_value) {
                            uses += 1;
                        }
                    });
                }
                let shape = match &block.term {
                    Terminator::Branch {
                        cond: Operand::Value(cond),
                        then_target,
                        else_target,
                    } if *cond == has_next_value => Some((
                        then_target.0,
                        then_target.1.clone(),
                        else_target.0,
                        else_target.1.clone(),
                    )),
                    _ => None,
                };
                (uses, shape)
            };
            let Some((then_target, then_args, else_target, else_args)) = branch_shape else {
                return Err(LowerError::UnsupportedIterationShape {
                    block: block_id,
                    reason: "iteration must be followed by a direct Branch on has_next",
                });
            };
            if has_next_uses != 1 {
                return Err(LowerError::UnsupportedIterationShape {
                    block: block_id,
                    reason: "has_next result has uses other than the branch condition",
                });
            }
            let item_reg = *value_regs
                .get(&item_value)
                .ok_or(LowerError::MissingValueRegister(item_value))?;
            let next_state = match next_state_value {
                Some(value) => Some(
                    *value_regs
                        .get(&value)
                        .ok_or(LowerError::MissingValueRegister(value))?,
                ),
                None => None,
            };
            let base = match &inst.kind {
                InstKind::IterNext { slot } => *iter_loop_bases
                    .get(slot)
                    .ok_or(LowerError::UnresolvedIterStateSlot { slot: *slot })?,
                InstKind::RangeNext { .. } => *range_next_bases
                    .get(&(block_id, last_index))
                    .ok_or(LowerError::UnresolvedRangeLoop {
                        block: block_id,
                        value: ValueId(0),
                    })?,
                _ => unreachable!(),
            };
            let done_label = new_label(&mut labels)?;
            let plan = NextPlan {
                base,
                item: item_reg,
                next_state,
                done_label,
                then_target,
                then_args,
                else_target,
                else_args,
                range_next: is_range_next,
            };
            let plan_index = next_plans.len();
            next_plans.push(plan);
            block_next_plan.insert(block_id, plan_index);
        }

        // Convert patterns with register/slot bindings resolved.
        let mut patterns = Vec::with_capacity(function.patterns.len());
        for pattern in &function.patterns {
            patterns.push(convert_pattern(pattern, &value_regs)?);
        }

        Ok(Self {
            function,
            block_params,
            block_inst_lens,
            value_regs,
            local_count,
            temp_base,
            copy_scratch_local,
            scratch_base: fixed_max,
            temp_cursor: fixed_max,
            temp_high: fixed_max,
            block_labels,
            labels,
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
            patterns,
            constructs: Vec::new(),
            variant_heads: Vec::new(),
            raises: Vec::new(),
            binding_targets: Vec::new(),
            for_descs: Vec::new(),
            finally_descs: Vec::new(),
            inline_ranges: Vec::new(),
            param_bounds,
            param_bound_branches,
            iter_loop_bases,
            range_loop_bases,
            range_next_bases,
            next_plans,
            block_next_plan,
            handlers,
            await_labels,
            await_spills,
            await_metas: Vec::new(),
            pending_cleanup_start: None,
        })
    }

    // ---- emission helpers ------------------------------------------------

    fn fresh_label(&mut self) -> Result<LabelId, LowerError> {
        new_label(&mut self.labels)
    }

    fn place_label(&mut self, label: LabelId) -> Result<(), LowerError> {
        let index = label.index();
        if index >= self.labels.len() {
            return Err(LowerError::UnplacedLabel(label));
        }
        if self.labels[index].is_some() {
            return Err(LowerError::DuplicateLabelPlacement(label));
        }
        self.labels[index] =
            Some(u32::try_from(self.insts.len()).map_err(|_| LowerError::DescriptorOverflow)?);
        Ok(())
    }

    fn push_inst(&mut self, inst: LirInst) -> Result<(), LowerError> {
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

    fn reg(&self, value: ValueId) -> Result<Register, LowerError> {
        self.value_regs
            .get(&value)
            .copied()
            .ok_or(LowerError::MissingValueRegister(value))
    }

    fn value_operand(&self, operand: Operand) -> Result<LirValue, LowerError> {
        match operand {
            Operand::Value(value) => Ok(LirValue::Reg(self.reg(value)?)),
            Operand::Const(id) => Ok(LirValue::Const(id)),
        }
    }

    fn materialize_reg(&mut self, operand: Operand, line: Line) -> Result<Register, LowerError> {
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

    fn add_list_desc(&mut self, desc: ListDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.list_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.list_descs.push(desc);
        Ok(index)
    }

    fn add_map_desc(&mut self, desc: MapDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.map_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.map_descs.push(desc);
        Ok(index)
    }

    fn add_attr_desc(&mut self, desc: AttrDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.attr_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.attr_descs.push(desc);
        Ok(index)
    }

    fn add_index_desc(&mut self, desc: IndexDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.index_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.index_descs.push(desc);
        Ok(index)
    }

    fn add_slice_desc(&mut self, desc: SliceDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.slice_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.slice_descs.push(desc);
        Ok(index)
    }

    fn add_format_desc(&mut self, desc: FormatDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.format_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.format_descs.push(desc);
        Ok(index)
    }

    fn add_call_desc(&mut self, desc: CallDesc) -> Result<u32, LowerError> {
        let index = u32::try_from(self.calls.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.calls.push(desc);
        Ok(index)
    }

    fn add_method_desc(&mut self, desc: MethodDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.methods.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.methods.push(desc);
        Ok(index)
    }

    fn add_assign_desc(&mut self, desc: AssignDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.assigns.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.assigns.push(desc);
        Ok(index)
    }

    fn add_construct_desc(&mut self, desc: ConstructDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.constructs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.constructs.push(desc);
        Ok(index)
    }

    fn add_variant_head_desc(&mut self, desc: VariantHeadDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.variant_heads.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.variant_heads.push(desc);
        Ok(index)
    }

    fn add_raise_desc(&mut self, desc: RaiseDesc) -> Result<u32, LowerError> {
        let index = u32::try_from(self.raises.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.raises.push(desc);
        Ok(index)
    }

    fn add_binding_target(&mut self, target: LirBindingTarget) -> Result<u32, LowerError> {
        let index = u32::try_from(self.binding_targets.len())
            .map_err(|_| LowerError::DescriptorOverflow)?;
        self.binding_targets.push(target);
        Ok(index)
    }

    fn add_for_desc(&mut self, desc: ForDesc) -> Result<u32, LowerError> {
        let index =
            u32::try_from(self.for_descs.len()).map_err(|_| LowerError::DescriptorOverflow)?;
        self.for_descs.push(desc);
        Ok(index)
    }

    // ---- clone/drop ------------------------------------------------------

    fn emit_clone_value(
        &mut self,
        source: Register,
        destination: Register,
        line: Line,
    ) -> Result<(), LowerError> {
        if source < self.local_count {
            self.push_inst(LirInst::new(
                CoreOp::LoadLocal,
                LirOperand::Register(destination),
                LirOperand::Local(LocalId(source)),
                LirOperand::None,
                None,
                line,
            ))
        } else {
            let scratch = self
                .copy_scratch_local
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

    fn emit_drop(&mut self, operand: Operand, line: Line) -> Result<(), LowerError> {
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
            let dest = *self
                .value_regs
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
                        if src >= self.local_count {
                            *source_counts.entry(src).or_insert(0) += 1;
                        }
                        continue;
                    }
                    if src >= self.local_count {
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
                LirValue::Reg(reg) if reg >= self.local_count => Some(reg),
                _ => None,
            })
            .collect();
        let dests: BTreeSet<Register> = actions.iter().map(|action| action.dest).collect();
        let local_dests = actions.iter().any(|action| action.dest < self.local_count);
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
                    LirValue::Reg(src) if src < self.local_count => {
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
            if src < self.local_count {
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
                let scratch = self
                    .copy_scratch_local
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
                LirValue::Reg(src) if src < self.local_count => {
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

    fn emit_edge_jump(&mut self, target: BlockId, args: &[Operand]) -> Result<(), LowerError> {
        self.emit_parallel_copies(target, args)?;
        let label = self.block_labels[target.index()];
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
        let entry_index = self.function.entry.index();
        let mut order = Vec::with_capacity(blocks.len());
        order.push(self.function.entry);
        for index in 0..blocks.len() {
            if index != entry_index {
                order.push(BlockId(index as u32));
            }
        }

        for block_id in order {
            let block = &blocks[block_id.index()];
            let label = self.block_labels[block_id.index()];
            let start =
                u32::try_from(self.insts.len()).map_err(|_| LowerError::DescriptorOverflow)?;
            self.place_label(label)?;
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
                if let Some(handler) = inst.error_edge {
                    for slot in &mut self.protected[inst_start..] {
                        *slot = Some(handler);
                    }
                }
            }
            let saved_cursor = self.temp_cursor;
            if let Some(&plan_index) = self.block_next_plan.get(&block_id) {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: block.insts.len(),
                    });
                }
                let plan = self.next_plans[plan_index].clone();
                self.emit_parallel_copies(plan.then_target, &plan.then_args)?;
                let label = self.block_labels[plan.then_target.index()];
                self.push_inst(LirInst::new(
                    CoreOp::Jump,
                    LirOperand::None,
                    LirOperand::None,
                    LirOperand::None,
                    Some(label),
                    Line::INTERNAL,
                ))?;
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
                )?;
            }
            self.temp_cursor = saved_cursor;
            let end =
                u32::try_from(self.insts.len()).map_err(|_| LowerError::DescriptorOverflow)?;
            self.block_spans.push(LirBlockSpan {
                block: block_id,
                label,
                start,
                end,
            });
        }

        // Done/else edge blocks for iteration Next operations.
        let plans = self.next_plans.clone();
        for plan in &plans {
            self.place_label(plan.done_label)?;
            self.emit_parallel_copies(plan.else_target, &plan.else_args)?;
            let label = self.block_labels[plan.else_target.index()];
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
        let handler_plans: Vec<HandlerPlan> = self.handlers.values().copied().collect();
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
        let mut max_registers = self.temp_high.max(self.local_count).max(1);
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
                let plan = self
                    .handlers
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

        let mut labels = Vec::with_capacity(self.labels.len());
        for (index, target) in self.labels.iter().enumerate() {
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
        if let Some(scratch) = self.copy_scratch_local {
            if locals.len() <= scratch.index() {
                locals.push(LocalDecl {
                    name: "<copy>".into(),
                });
            }
        }

        let awaits = self.await_metas;

        Ok(LFunction {
            name: self.function.name,
            is_function: self.function.is_function,
            is_async: self.function.is_async,
            flow_line_zero: false,
            repl_result: false,
            params: self.function.param_decls,
            self_slot,
            locals,
            capture_sources: self.function.captures,
            capture_names: self.function.capture_names,
            local_count: self.local_count,
            temp_base: self.temp_base,
            max_registers,
            copy_scratch_local: self.copy_scratch_local,
            constants: self.function.constants,
            names: self.function.names,
            cleanups: self.function.cleanups,
            value_registers: self.value_regs,
            insts: self.insts,
            labels,
            entry: self.block_labels[self.function.entry.index()],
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
            patterns: self.patterns,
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
        })
    }

    // ---- terminator lowering ---------------------------------------------

    fn lower_terminator(
        &mut self,
        block_id: BlockId,
        term: &Terminator,
        pending_safepoint: Option<(Line, Option<BlockId>)>,
        terminally_errors: bool,
    ) -> Result<(), LowerError> {
        match term {
            Terminator::Jump(target, args) => {
                let target_label = self.block_labels[target.index()];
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
                if let Some(&(param_index, line)) = self.param_bound_branches.get(&block_id) {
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
                    self.emit_edge_jump(else_target.0, &else_target.1)?;
                    self.temp_cursor = saved;
                    self.place_label(bound_arm)?;
                    self.emit_edge_jump(then_target.0, &then_target.1)?;
                    self.temp_cursor = saved;
                } else {
                    let saved = self.temp_cursor;
                    let cond_reg = self.materialize_reg(*cond, Line::INTERNAL)?;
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
                    self.emit_edge_jump(then_target.0, &then_target.1)?;
                    self.temp_cursor = saved;
                    self.place_label(else_arm)?;
                    self.emit_edge_jump(else_target.0, &else_target.1)?;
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
                    self.emit_edge_jump(case.target, &case.args)?;
                    self.temp_cursor = after_scrutinee;
                    self.place_label(skip)?;
                }
                self.temp_cursor = after_scrutinee;
                self.emit_edge_jump(default.0, &default.1)?;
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
                    *self
                        .await_labels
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
                let resume_label = self.block_labels[resume.0.index()];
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
                        let plan = self.handlers.get(target).ok_or_else(|| {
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
                    spilled_slots: self
                        .await_spills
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

    fn lower_inst(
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
                    let info = self.param_bounds.get(&value).ok_or(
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
                        if local.index() >= self.local_count as usize {
                            return Err(LowerError::LocalOutOfRange(*local));
                        }
                        self.push_inst(LirInst::new(
                            CoreOp::LoadLocal,
                            LirOperand::Register(dst),
                            LirOperand::Local(*local),
                            LirOperand::None,
                            None,
                            line,
                        ))?;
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
                SlotRef::Local(local) if self.iter_loop_bases.contains_key(local) => {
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
                    let base = self.iter_loop_bases[local];
                    for offset in 0..4 {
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
                    if local.index() >= self.local_count as usize {
                        return Err(LowerError::LocalOutOfRange(*local));
                    }
                    let src = self.materialize_reg(*value, line)?;
                    self.push_inst(LirInst::new(
                        CoreOp::StoreLocal,
                        LirOperand::Local(*local),
                        LirOperand::Register(src),
                        LirOperand::None,
                        None,
                        line,
                    ))?;
                    // STORE_LOCAL copies its source register into the local
                    // slot. The SSA StoreSlot consumes a linear value (and a
                    // constant materialization is instruction-local scratch),
                    // so release the consumed temp immediately; otherwise the
                    // value would stay reachable in the dead temp slot until
                    // frame exit, delaying deterministic RC drops.
                    let consumed_linear_temp = src >= self.local_count
                        && match value {
                            Operand::Const(_) => true,
                            Operand::Value(value_id) => self
                                .function
                                .value_class(*value_id)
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
                let lhs_reg = self.materialize_reg(*lhs, line)?;
                let rhs_reg = self.materialize_reg(*rhs, line)?;
                let core =
                    binary_core_op(*op).ok_or(LowerError::UnsupportedBinaryOp { op: *op, line })?;
                self.push_inst(LirInst::new(
                    core,
                    LirOperand::Register(dst),
                    LirOperand::Register(lhs_reg),
                    LirOperand::Register(rhs_reg),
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
                let desc = self.add_index_desc(IndexDesc { key: key_value })?;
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
                let desc = self.add_format_desc(FormatDesc { parts: desc_parts })?;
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
                        MethodReceiverDesc::Place(PlaceDesc::from_place(place, &self.value_regs))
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
                let place_desc = PlaceDesc::from_place(place, &self.value_regs);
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
                if pattern.index() >= self.patterns.len() {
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
                if pattern.index() >= self.patterns.len() {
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
                let state_dst = first_result(0)?;
                let result_value = inst.results[0];
                let base = *self.range_loop_bases.get(&result_value).ok_or(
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
                self.push_inst(LirInst::new(
                    CoreOp::LoadNone,
                    LirOperand::Register(state_dst),
                    LirOperand::None,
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
                let plan_index = *self.block_next_plan.get(&block_id).ok_or(
                    LowerError::UnsupportedIterationShape {
                        block: block_id,
                        reason: "RangeNext is not followed by a Branch on has_next",
                    },
                )?;
                let plan = self.next_plans[plan_index].clone();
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
                if let Some(next_state) = plan.next_state {
                    self.push_inst(LirInst::new(
                        CoreOp::LoadNone,
                        LirOperand::Register(next_state),
                        LirOperand::None,
                        LirOperand::None,
                        None,
                        line,
                    ))?;
                }
            }
            InstKind::IterPrepare { iter, slot } => {
                let base = *self
                    .iter_loop_bases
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
                        if source < self.local_count {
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
                let plan_index = *self.block_next_plan.get(&block_id).ok_or(
                    LowerError::UnsupportedIterationShape {
                        block: block_id,
                        reason: "IterNext is not followed by a Branch on has_next",
                    },
                )?;
                let plan = self.next_plans[plan_index].clone();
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

// ---- helpers ---------------------------------------------------------------

fn new_label(labels: &mut Vec<Option<u32>>) -> Result<LabelId, LowerError> {
    let index = u32::try_from(labels.len()).map_err(|_| LowerError::DescriptorOverflow)?;
    labels.push(None);
    Ok(LabelId(index))
}

fn alloc_fixed_block(next_register: &mut Register) -> Result<Register, LowerError> {
    if (*next_register as u32) + 4 > u16::MAX as u32 {
        return Err(LowerError::RegisterOverflow);
    }
    let base = *next_register;
    *next_register += 4;
    Ok(base)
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

fn convert_pattern(
    pattern: &Pattern,
    value_regs: &HashMap<ValueId, Register>,
) -> Result<PatternDesc, LowerError> {
    Ok(match pattern {
        Pattern::Wildcard => PatternDesc::Wildcard,
        Pattern::Bind(target) => PatternDesc::Bind(LirBindingTarget::from_value_target(*target)),
        Pattern::Literal(id) => PatternDesc::Literal(*id),
        Pattern::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(convert_pattern(item, value_regs)?);
            }
            PatternDesc::List(out)
        }
        Pattern::Variant {
            root,
            head,
            variant,
            fields,
            resolved_head,
        } => {
            let mut out_fields = Vec::with_capacity(fields.len());
            for (name, field) in fields {
                out_fields.push((*name, convert_pattern(field, value_regs)?));
            }
            let resolved_head = match resolved_head {
                Some(Operand::Value(value)) => {
                    let reg = *value_regs
                        .get(value)
                        .ok_or(LowerError::MissingValueRegister(*value))?;
                    Some(LirValue::Reg(reg))
                }
                Some(Operand::Const(id)) => Some(LirValue::Const(*id)),
                None => None,
            };
            PatternDesc::Variant {
                root: *root,
                head: head.clone(),
                variant: *variant,
                fields: out_fields,
                resolved_head,
            }
        }
    })
}

fn infer_self_slot(function: &CFunction) -> Option<LocalId> {
    if !function.is_function
        || function.name.is_empty()
        || function.name == "<function>"
        || function.name == "<module>"
    {
        return None;
    }
    function
        .locals
        .first()
        .is_some_and(|local| local.name == function.name)
        .then_some(LocalId(0))
}

fn block_successors(function: &CFunction, block: &Block) -> Vec<usize> {
    let mut out = Vec::new();
    let mut push = |target: BlockId| {
        if target.index() < function.blocks.len() {
            out.push(target.index());
        }
    };
    match &block.term {
        Terminator::Jump(target, _) => push(*target),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            push(then_target.0);
            push(else_target.0);
        }
        Terminator::Switch { cases, default, .. } => {
            for case in cases {
                push(case.target);
            }
            push(default.0);
        }
        Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
        Terminator::Await {
            resume, error_edge, ..
        } => {
            push(resume.0);
            if let Some(target) = error_edge {
                push(*target);
            }
        }
    }
    for inst in &block.insts {
        if let Some(target) = inst.error_edge {
            push(target);
        }
    }
    out
}

fn compute_live_in(function: &CFunction) -> Vec<BTreeSet<ValueId>> {
    let n = function.blocks.len();
    let mut use_up: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
    let mut defs: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
    for (bi, block) in function.blocks.iter().enumerate() {
        let mut defined: BTreeSet<ValueId> = block.params.iter().copied().collect();
        let mut uses = BTreeSet::new();
        for inst in &block.insts {
            let mut record_use = |operand: Operand| {
                if let Operand::Value(value) = operand {
                    if !defined.contains(&value) {
                        uses.insert(value);
                    }
                }
            };
            visit_inst_operands(&inst.kind, &mut record_use);
            visit_pattern_id_operands(&inst.kind, &function.patterns, &mut record_use);
            defined.extend(inst.results.iter().copied());
        }
        visit_terminator_operands(&block.term, &mut |operand| {
            if let Operand::Value(value) = operand {
                if !defined.contains(&value) {
                    uses.insert(value);
                }
            }
        });
        defs[bi] = defined;
        use_up[bi] = uses;
    }
    let successors: Vec<Vec<usize>> = function
        .blocks
        .iter()
        .map(|block| block_successors(function, block))
        .collect();
    let mut live_in: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
    loop {
        let mut changed = false;
        for bi in 0..n {
            let mut live_out = BTreeSet::new();
            for &succ in &successors[bi] {
                live_out.extend(live_in[succ].iter().copied());
            }
            let mut incoming = use_up[bi].clone();
            for value in live_out {
                if !defs[bi].contains(&value) {
                    incoming.insert(value);
                }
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
    live_in
}
