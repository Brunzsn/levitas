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
use crate::core_isa::{CoreOp, OperandKind, OperandRole, OperandSlot};
use levitas_ir::ssa::{Block, CFunction, FlowKind, Inst, InstKind, Terminator};
use levitas_core::ops::{BinaryOp, UnaryOp};
use levitas_core::value::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

/// Explicit failure while lowering SSA to LIR. Lowering never guesses or
/// silently drops an operation it cannot represent faithfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LowerError {
    /// The input SSA function did not pass the committed SSA verifier.
    SsaVerificationFailed(Vec<levitas_ir::ssa::VerifyError>),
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
    deferred_branch_edges: Vec<(LabelId, BlockId, Vec<Operand>)>,
    // plans
    param_bounds: HashMap<ValueId, ParamBoundInfo>,
    param_bound_branches: HashMap<BlockId, (u16, Line)>,
    iter_loop_bases: HashMap<LocalId, Register>,
    range_loop_bases: HashMap<ValueId, Register>,
    range_state_locals: HashMap<LocalId, Register>,
    range_next_bases: HashMap<(BlockId, usize), Register>,
    next_plans: Vec<NextPlan>,
    block_next_plan: HashMap<BlockId, usize>,
    handlers: BTreeMap<BlockId, HandlerPlan>,
    await_labels: HashMap<BlockId, LabelId>,
    await_spills: HashMap<BlockId, Vec<Register>>,
    await_metas: Vec<AwaitMeta>,
    pending_cleanup_start: Option<(u32, CleanupId)>,
    block_init_in: Vec<u64>,
    init_words: usize,
    current_init_locals: Vec<u64>,
    forwardable_loads: Vec<usize>,
    scalar_locals: HashSet<Register>,
}

impl Lowerer {
    fn new(function: CFunction) -> Result<Self, LowerError> {
        if function.entry.index() >= function.blocks.len() {
            // SSA verification should have caught this; render it explicitly.
            return Err(LowerError::SsaVerificationFailed(vec![
                levitas_ir::ssa::VerifyError::EntryBlockOutOfRange(function.entry),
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
                    levitas_ir::ssa::VerifyError::InvalidErrorEdgeTarget {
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
            let done_label = if else_args.is_empty() {
                block_labels[else_target.index()]
            } else {
                new_label(&mut labels)?
            };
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

        let init_words = function.locals.len().div_ceil(64).max(1);
        let block_init_in = compute_block_initialized_locals(&function, init_words);

        // Convert patterns with register/slot bindings resolved.
        let mut patterns = Vec::with_capacity(function.patterns.len());
        for pattern in &function.patterns {
            patterns.push(convert_pattern(pattern, &value_regs)?);
        }

        let scalar_locals = infer_scalar_local_registers(&function);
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
            deferred_branch_edges: Vec::new(),
            param_bounds,
            param_bound_branches,
            iter_loop_bases,
            range_loop_bases,
            range_state_locals,
            range_next_bases,
            next_plans,
            block_next_plan,
            handlers,
            await_labels,
            await_spills,
            await_metas: Vec::new(),
            pending_cleanup_start: None,
            block_init_in,
            init_words,
            current_init_locals: vec![0u64; init_words],
            forwardable_loads: Vec::with_capacity(32),
            scalar_locals,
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

    fn binary_operand(&self, operand: Operand) -> Result<LirOperand, LowerError> {
        match operand {
            Operand::Value(value) => Ok(LirOperand::Register(self.reg(value)?)),
            Operand::Const(id) => Ok(LirOperand::Const(id)),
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

    /// Emit a direct local-slot store. Constants load straight into the
    /// local register, a self-copy is a no-op, and linear temporary sources
    /// are cleared after the copying STORE_LOCAL.
    fn emit_local_store(
        &mut self,
        local: LocalId,
        value: Operand,
        line: Line,
    ) -> Result<(), LowerError> {
        if local.index() >= self.local_count as usize {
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
        let consumed_linear_temp = src >= self.local_count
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

    // ---- LIR peepholes ---------------------------------------------------

    fn inst_descriptor_use_count(&self, inst: &LirInst, reg: Register) -> usize {
        let mut count = 0usize;
        match inst.op {
            CoreOp::Call => {
                if let LirOperand::CallDesc(idx) = inst.b {
                    if let Some(desc) = self.calls.get(idx as usize) {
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
                    if let Some(desc) = self.methods.get(idx as usize) {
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
                    if let Some(desc) = self.index_descs.get(idx as usize) {
                        count += lir_value_uses_reg(desc.key, reg);
                    }
                }
            }
            CoreOp::Slice => {
                if let LirOperand::SliceDesc(idx) = inst.c {
                    if let Some(desc) = self.slice_descs.get(idx as usize) {
                        for value in [desc.start, desc.stop, desc.step].into_iter().flatten() {
                            count += lir_value_uses_reg(value, reg);
                        }
                    }
                }
            }
            CoreOp::Format => {
                if let LirOperand::FormatDesc(idx) = inst.b {
                    if let Some(desc) = self.format_descs.get(idx as usize) {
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
                    if let Some(desc) = self.list_descs.get(idx as usize) {
                        for item in &desc.items {
                            count += lir_value_uses_reg(*item, reg);
                        }
                    }
                }
            }
            CoreOp::MakeMap => {
                if let LirOperand::MapDesc(idx) = inst.b {
                    if let Some(desc) = self.map_descs.get(idx as usize) {
                        for (key, value) in &desc.entries {
                            count += lir_value_uses_reg(*key, reg);
                            count += lir_value_uses_reg(*value, reg);
                        }
                    }
                }
            }
            CoreOp::Construct => {
                if let LirOperand::ConstructDesc(idx) = inst.b {
                    if let Some(desc) = self.constructs.get(idx as usize) {
                        count += construct_desc_uses_reg(desc, reg);
                    }
                }
            }
            CoreOp::AssignPlace => {
                if let LirOperand::AssignDesc(idx) = inst.a {
                    if let Some(desc) = self.assigns.get(idx as usize) {
                        count += lir_value_uses_reg(desc.value, reg);
                        count += place_desc_uses_reg(&desc.place, reg);
                    }
                }
            }
            CoreOp::ForPrepare => {
                if let LirOperand::ForDesc(idx) = inst.b {
                    if let Some(desc) = self.for_descs.get(idx as usize) {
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
                    if let Some(pattern) = self.patterns.get(idx as usize) {
                        count += pattern_desc_uses_reg(pattern, reg);
                    }
                }
            }
            _ => {}
        }
        count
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
                    if let Some(desc) = self.calls.get_mut(idx as usize) {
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
                    if let Some(desc) = self.methods.get_mut(idx as usize) {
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
                    if let Some(desc) = self.index_descs.get_mut(idx as usize) {
                        changed += rewrite_lir_value(&mut desc.key, from, to);
                    }
                }
            }
            CoreOp::Slice => {
                if let LirOperand::SliceDesc(idx) = inst.c {
                    if let Some(desc) = self.slice_descs.get_mut(idx as usize) {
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
                    if let Some(desc) = self.format_descs.get_mut(idx as usize) {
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
                    if let Some(desc) = self.list_descs.get_mut(idx as usize) {
                        for item in &mut desc.items {
                            changed += rewrite_lir_value(item, from, to);
                        }
                    }
                }
            }
            CoreOp::MakeMap => {
                if let LirOperand::MapDesc(idx) = inst.b {
                    if let Some(desc) = self.map_descs.get_mut(idx as usize) {
                        for (key, value) in &mut desc.entries {
                            changed += rewrite_lir_value(key, from, to);
                            changed += rewrite_lir_value(value, from, to);
                        }
                    }
                }
            }
            CoreOp::Construct => {
                if let LirOperand::ConstructDesc(idx) = inst.b {
                    if let Some(desc) = self.constructs.get_mut(idx as usize) {
                        changed += rewrite_construct_desc(desc, from, to);
                    }
                }
            }
            CoreOp::AssignPlace => {
                if let LirOperand::AssignDesc(idx) = inst.a {
                    if let Some(desc) = self.assigns.get_mut(idx as usize) {
                        changed += rewrite_lir_value(&mut desc.value, from, to);
                        changed += rewrite_place_desc(&mut desc.place, from, to);
                    }
                }
            }
            CoreOp::ForPrepare => {
                if let LirOperand::ForDesc(idx) = inst.b {
                    if let Some(desc) = self.for_descs.get_mut(idx as usize) {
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
                    if let Some(pattern) = self.patterns.get_mut(idx as usize) {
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
                        self.binding_targets.get(idx as usize),
                        Some(LirBindingTarget::Register(target)) if *target == reg
                    )
                } else {
                    false
                }
            }
            CoreOp::Construct => {
                if let LirOperand::ConstructDesc(idx) = inst.b {
                    matches!(
                        self.constructs.get(idx as usize),
                        Some(ConstructDesc::PrepareHead { variant_selected, .. })
                            if *variant_selected == reg
                    )
                } else {
                    false
                }
            }
            CoreOp::ForNext => {
                if let LirOperand::ForDesc(idx) = inst.b {
                    match self.for_descs.get(idx as usize) {
                        Some(ForDesc::IterNext { item, .. }) => *item == reg,
                        Some(ForDesc::RangeNext {
                            item, next_state, ..
                        }) => *item == reg || *next_state == reg,
                        _ => false,
                    }
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn inst_clobbers_local(&self, inst: &LirInst, local: u16) -> bool {
        for desc in inst.op.meta().operands {
            if !matches!(desc.role, OperandRole::Write | OperandRole::ReadWrite) {
                continue;
            }
            let operand = match desc.slot {
                OperandSlot::A => inst.a,
                OperandSlot::B => inst.b,
                OperandSlot::C => inst.c,
                OperandSlot::Extra => continue,
            };
            if operand == LirOperand::Register(local) {
                return true;
            }
        }
        match inst.op {
            CoreOp::StoreLocal => inst.a == LirOperand::Local(LocalId(local)),
            CoreOp::AssignPlace => {
                if let LirOperand::AssignDesc(idx) = inst.a {
                    self.assigns.get(idx as usize).is_some_and(|desc| {
                        matches!(desc.place.root, LirSlotRef::Local(l) if l.0 == local)
                    })
                } else {
                    false
                }
            }
            CoreOp::MethodCall => {
                if let LirOperand::MethodDesc(idx) = inst.b {
                    self.methods.get(idx as usize).is_some_and(|desc| {
                        matches!(&desc.receiver, MethodReceiverDesc::Place(place)
                            if matches!(place.root, LirSlotRef::Local(l) if l.0 == local))
                    })
                } else {
                    false
                }
            }
            CoreOp::BindPattern => {
                if let LirOperand::PatternDesc(idx) = inst.a {
                    self.patterns
                        .get(idx as usize)
                        .is_some_and(|pattern| pattern_binds_register(pattern, local))
                } else {
                    false
                }
            }
            CoreOp::BindCaught => {
                if let LirOperand::BindingTargetDesc(idx) = inst.a {
                    matches!(
                        self.binding_targets.get(idx as usize),
                        Some(LirBindingTarget::Register(reg)) if *reg == local
                    )
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Labels that are actual control-flow targets (or entry/metadata
    /// anchors). Block layout labels that no jump/metadata references are
    /// only diagnostic markers and must not block straight-line peepholes.
    fn control_referenced_labels(&self) -> HashSet<LabelId> {
        let mut set = HashSet::new();
        if let Some(&entry) = self.block_labels.get(self.function.entry.index()) {
            set.insert(entry);
        }
        for inst in &self.insts {
            if let Some(target) = inst.target {
                set.insert(target);
            }
        }
        for desc in &self.finally_descs {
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
        for meta in &self.await_metas {
            set.insert(meta.await_label);
            set.insert(meta.resume);
            if let Some(target) = meta.error_handler {
                set.insert(target);
            }
        }
        for desc in &self.for_descs {
            match desc {
                ForDesc::IterNext { done, .. } | ForDesc::RangeNext { done, .. } => {
                    set.insert(*done);
                }
                _ => {}
            }
        }
        for plan in self.handlers.values() {
            set.insert(plan.trampoline);
            set.insert(plan.landing);
        }
        for label in self.await_labels.values() {
            set.insert(*label);
        }
        set
    }
    fn operand_is_known_scalar(
        &self,
        operand: LirOperand,
        scalar_regs: &HashSet<Register>,
    ) -> bool {
        match operand {
            LirOperand::Const(id) => self
                .function
                .constants
                .get(id.index())
                .is_some_and(lower_const_is_scalar),
            LirOperand::Register(reg) => {
                if reg >= self.local_count {
                    scalar_regs.contains(&reg)
                } else {
                    self.scalar_locals.contains(&reg)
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
        let desc = self.calls.get(idx as usize)?;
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
        let len = self.insts.len();
        if len == 0 {
            return;
        }
        if len == 1
            && matches!(self.insts[0].op, CoreOp::Return | CoreOp::ReturnNone)
        {
            return;
        }
        let mut keep = vec![true; len];
        let referenced_labels = self.control_referenced_labels();
        let mut scalar_regs: HashSet<Register> = HashSet::new();
        for (value, class) in &self.function.value_classes {
            if *class == ValueClass::Scalar {
                if let Some(&reg) = self.value_regs.get(value) {
                    if reg >= self.local_count {
                        scalar_regs.insert(reg);
                    }
                }
            }
        }

        loop {
            let mut changed = false;
            // Rule 0: a Clone of a temp whose only read is the clone itself
            // (its original is immediately dropped) is a plain MOVE_REG.
            if let Some(scratch) = self.copy_scratch_local {
                for i in 0..len.saturating_sub(2) {
                    if !(keep[i] && keep[i + 1] && keep[i + 2]) {
                        continue;
                    }
                    let (LirOperand::Local(store_local), LirOperand::Register(src)) =
                        (self.insts[i].a, self.insts[i].b)
                    else {
                        continue;
                    };
                    if self.insts[i].op != CoreOp::StoreLocal
                        || store_local != scratch
                        || src < self.local_count
                    {
                        continue;
                    }
                    let LirOperand::Register(dst) = self.insts[i + 1].a else {
                        continue;
                    };
                    if self.insts[i + 1].op != CoreOp::LoadLocal
                        || self.insts[i + 1].b != LirOperand::Local(scratch)
                        || self.insts[i + 2].op != CoreOp::LoadNone
                        || self.insts[i + 2].a != LirOperand::Register(scratch.0)
                    {
                        continue;
                    }
                    if has_referenced_label_between(
                        &self.labels,
                        &referenced_labels,
                        i,
                        i + 2,
                        true,
                    ) {
                        continue;
                    }
                    if !(i + 3 < len
                        && keep[i + 3]
                        && self.insts[i + 3].op == CoreOp::LoadNone
                        && self.insts[i + 3].a == LirOperand::Register(src))
                    {
                        continue;
                    }
                    let mut total_uses = 0usize;
                    for j in 0..len {
                        if !keep[j] || j == i {
                            continue;
                        }
                        let inst = &self.insts[j];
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
                    let src_scalar = scalar_regs.remove(&src);
                    scalar_regs.remove(&dst);
                    if src_scalar {
                        scalar_regs.insert(dst);
                    }
                    self.insts[i].op = CoreOp::MoveReg;
                    self.insts[i].a = LirOperand::Register(dst);
                    self.insts[i].b = LirOperand::Register(src);
                    keep[i + 1] = false;
                    keep[i + 2] = false;
                    keep[i + 3] = false;
                    changed = true;
                }
            }
            // Rule 0f: clone of a temporary that was loaded from a lexical
            // local via the copy scratch becomes a direct LOAD_LOCAL from
            // that local when the local was not modified in between.
            if let Some(scratch) = self.copy_scratch_local {
                for i in 0..len.saturating_sub(2) {
                    if !(keep[i] && keep[i + 1] && keep[i + 2]) {
                        continue;
                    }
                    let (LirOperand::Local(store_local), LirOperand::Register(src)) =
                        (self.insts[i].a, self.insts[i].b)
                    else {
                        continue;
                    };
                    if self.insts[i].op != CoreOp::StoreLocal
                        || store_local != scratch
                        || src < self.local_count
                    {
                        continue;
                    }
                    let LirOperand::Register(dst) = self.insts[i + 1].a else {
                        continue;
                    };
                    if dst < self.local_count || dst == src {
                        continue;
                    }
                    if self.insts[i + 1].op != CoreOp::LoadLocal
                        || self.insts[i + 1].b != LirOperand::Local(scratch)
                        || self.insts[i + 2].op != CoreOp::LoadNone
                        || self.insts[i + 2].a != LirOperand::Register(scratch.0)
                    {
                        continue;
                    }
                    if has_referenced_label_between(
                        &self.labels,
                        &referenced_labels,
                        i,
                        i + 2,
                        true,
                    ) {
                        continue;
                    }
                    let mut producer: Option<(usize, LocalId)> = None;
                    let mut unique = true;
                    for j in 0..len {
                        if !keep[j] || j == i {
                            continue;
                        }
                        let inst = &self.insts[j];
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
                    if !unique || local.0 as usize >= self.local_count as usize {
                        continue;
                    }
                    if self.function.captured_locals.contains(&local) {
                        continue;
                    }
                    if (producer_index + 1..i).any(|k| {
                        keep[k] && self.inst_clobbers_local(&self.insts[k], local.0)
                    }) {
                        continue;
                    }
                    self.insts[i].op = CoreOp::LoadLocal;
                    self.insts[i].a = LirOperand::Register(dst);
                    self.insts[i].b = LirOperand::Local(local);
                    self.insts[i].c = LirOperand::None;
                    let src_scalar = scalar_regs.contains(&src);
                    scalar_regs.remove(&dst);
                    if src_scalar {
                        scalar_regs.insert(dst);
                    }
                    self.forwardable_loads.push(i);
                    keep[i + 1] = false;
                    keep[i + 2] = false;
                    changed = true;
                }
            }
            // Rule 0i: moving a hidden temporary local into a destination
            // followed by clearing that local is one MOVE_REG when the local
            // is never read afterwards.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::LoadLocal {
                    continue;
                }
                let (LirOperand::Register(dst), LirOperand::Local(local)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if dst == local.0 || local.0 >= self.local_count {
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
                let Some(clear_index) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[clear_index].op != CoreOp::LoadConst
                    || self.insts[clear_index].a != LirOperand::Register(local.0)
                {
                    continue;
                }
                let LirOperand::Const(const_id) = self.insts[clear_index].b else {
                    continue;
                };
                if !self
                    .function
                    .constants
                    .get(const_id.index())
                    .is_some_and(|value| matches!(value, Value::None))
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    clear_index,
                    true,
                ) {
                    continue;
                }
                let mut read_after = false;
                for k in (clear_index + 1)..len {
                    if !keep[k] {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                self.insts[i].op = CoreOp::MoveReg;
                self.insts[i].b = LirOperand::Register(local.0);
                keep[clear_index] = false;
                changed = true;
            }            // Rule 0g: coalesce a LOAD_LOCAL whose only consuming use is a
            // MOVE_REG into writing the final destination directly and
            // retargeting any earlier descriptor/direct uses.
            for i in 0..len {
                if !keep[i]
                    || !is_simple_register_producer(self.insts[i].op)
                    || self.insts[i].op == CoreOp::LoadNone
                {
                    continue;
                }
                let LirOperand::Register(tmp) = self.insts[i].a else {
                    continue;
                };
                if tmp < self.local_count {
                    continue;
                }
                let mut move_pos: Option<(usize, Register)> = None;
                let mut uses: Vec<(usize, bool, bool)> = Vec::new();
                let mut ok = true;
                for j in 0..len {
                    if !keep[j] || j == i {
                        continue;
                    }
                    let inst = &self.insts[j];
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
                        && matches!(inst.a, LirOperand::Register(d) if d >= self.local_count)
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
                    &referenced_labels,
                    i,
                    move_index,
                    true,
                ) {
                    continue;
                }
                let mut dst_conflict = false;
                for k in 0..move_index {
                    if !keep[k] || k == i {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                        let inst = self.insts[j].clone();
                        if self.rewrite_inst_descriptor_uses(&inst, tmp, dst) == 0 {
                            rewritten_ok = false;
                            break;
                        }
                    }
                    if direct_site && rewrite_inst_direct_reads(&mut self.insts[j], tmp, dst) == 0 {
                        rewritten_ok = false;
                        break;
                    }
                }
                if !rewritten_ok {
                    continue;
                }
                self.insts[i].a = LirOperand::Register(dst);
                let tmp_scalar = scalar_regs.remove(&tmp);
                scalar_regs.remove(&dst);
                if tmp_scalar {
                    scalar_regs.insert(dst);
                }
                keep[move_index] = false;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(tmp)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }
            // Rule 0h: a temp local loaded and immediately cleared before
            // returning the loaded value is a single MOVE_REG out of the
            // local slot.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::LoadLocal {
                    continue;
                }
                let (LirOperand::Register(dst), LirOperand::Local(local)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if dst < self.local_count || dst == local.0 {
                    continue;
                }
                let Some(clear_index) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[clear_index].op != CoreOp::LoadConst
                    || self.insts[clear_index].a != LirOperand::Register(local.0)
                {
                    continue;
                }
                let LirOperand::Const(const_id) = self.insts[clear_index].b else {
                    continue;
                };
                if !self
                    .function
                    .constants
                    .get(const_id.index())
                    .is_some_and(|value| matches!(value, Value::None))
                {
                    continue;
                }
                let Some(return_index) = (clear_index + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[return_index].op != CoreOp::Return
                    || self.insts[return_index].a != LirOperand::Register(dst)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    return_index,
                    true,
                ) {
                    continue;
                }
                self.insts[i].op = CoreOp::MoveReg;
                self.insts[i].b = LirOperand::Register(local.0);
                keep[clear_index] = false;
                changed = true;
            }
            // Rule 0b: coalesce a single-use producer and its edge
            // MOVE_REG by writing the producer result directly into the
            // destination register.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::MoveReg {
                    continue;
                }
                let (LirOperand::Register(dst), LirOperand::Register(src)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if dst == src || dst < self.local_count || src < self.local_count {
                    continue;
                }
                let mut def_idx: Option<usize> = None;
                let mut unique_def = true;
                for j in 0..len {
                    if !keep[j] {
                        continue;
                    }
                    let inst = &self.insts[j];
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
                if !unique_def || !keep[j] {
                    continue;
                }
                let mut src_reads = 0usize;
                for k in 0..len {
                    if !keep[k] || k == i {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                    &referenced_labels,
                    j,
                    i,
                    true,
                ) {
                    continue;
                }
                let mut dst_conflict = false;
                for k in (j + 1)..i {
                    if !keep[k] {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                let src_scalar = scalar_regs.remove(&src);
                scalar_regs.remove(&dst);
                if src_scalar {
                    scalar_regs.insert(dst);
                }
                self.insts[j].a = LirOperand::Register(dst);
                keep[i] = false;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(src)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }
            // Rule 1: forward a forwardable LOAD_LOCAL temp into direct
            // local-register reads, and remove the load plus its dead clear.
            // Multiple uses are forwarded only for proven scalar values in
            // the same straight-line region so the lexical local stays
            // unmodified until every use.
            for i in 0..len {
                if !keep[i]
                    || self.insts[i].op != CoreOp::LoadLocal
                    || !self.forwardable_loads.contains(&i)
                {
                    continue;
                }
                let (LirOperand::Register(dst), LirOperand::Local(local)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if dst < self.local_count {
                    continue;
                }
                let mut total_uses = 0usize;
                let mut use_sites: Vec<(usize, bool)> = Vec::new();
                let mut max_use = i;
                let mut has_early_use = false;
                for j in 0..len {
                    if !keep[j] || j == i {
                        continue;
                    }
                    let inst = &self.insts[j];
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
                    scalar_regs.remove(&dst);
                    keep[i] = false;
                    for k in 0..len {
                        if keep[k]
                            && self.insts[k].op == CoreOp::LoadNone
                            && self.insts[k].a == LirOperand::Register(dst)
                        {
                            keep[k] = false;
                        }
                    }
                    changed = true;
                    continue;
                }
                let multi_use = total_uses > 1;
                let mut pattern_read_multi = false;
                if multi_use && !scalar_regs.contains(&dst) {
                    pattern_read_multi = use_sites.iter().all(|&(j, descriptor_site)| {
                        if descriptor_site {
                            return false;
                        }
                        let inst = &self.insts[j];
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
                                LirOperand::PatternDesc(pattern) => self
                                    .patterns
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
                    &referenced_labels,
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
                    !keep[j]
                        || matches!(
                            self.insts[j].op,
                            CoreOp::MoveReg | CoreOp::StoreGlobal
                        )
                }) {
                    continue;
                }
                if pattern_read_multi {
                    if self
                        .function
                        .captured_locals
                        .contains(&LocalId(local16))
                    {
                        continue;
                    }
                    if self.for_descs.iter().any(|desc| match desc {
                        ForDesc::IterNext { item, .. } => *item == local16,
                        ForDesc::RangeNext {
                            item, next_state, ..
                        } => *item == local16 || *next_state == local16,
                        _ => false,
                    }) {
                        continue;
                    }
                    if self
                        .await_metas
                        .iter()
                        .any(|meta| meta.result_register == local16)
                    {
                        continue;
                    }
                    if (0..len).any(|k| {
                        keep[k]
                            && k != i
                            && self.inst_clobbers_local(&self.insts[k], local16)
                    }) {
                        continue;
                    }
                } else if multi_use {
                    if (i + 1..=max_use).any(|k| {
                        keep[k] && self.inst_clobbers_local(&self.insts[k], local16)
                    }) {
                        continue;
                    }
                } else if (i + 1..max_use)
                    .any(|k| keep[k] && self.inst_clobbers_local(&self.insts[k], local16))
                {
                    continue;
                }
                let mut rewritten_any = false;
                let mut ok = true;
                for &(j, descriptor_site) in &use_sites {
                    if descriptor_site {
                        let inst = self.insts[j].clone();
                        if self.rewrite_inst_descriptor_uses(&inst, dst, local16) == 0 {
                            ok = false;
                            break;
                        }
                    }
                    if inst_direct_read_count(&self.insts[j], dst) > 0
                        && rewrite_inst_direct_reads(&mut self.insts[j], dst, local16) == 0
                    {
                        ok = false;
                        break;
                    }
                    if matches!(self.insts[j].op, CoreOp::GetIndex | CoreOp::GetAttr)
                        && self.insts[j].b == LirOperand::Register(local16)
                    {
                        match self.insts[j].c {
                            LirOperand::IndexDesc(index) => {
                                if let Some(desc) = self.index_descs.get_mut(index as usize) {
                                    desc.consume_base = false;
                                }
                            }
                            LirOperand::AttrDesc(index) => {
                                if let Some(desc) = self.attr_descs.get_mut(index as usize) {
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
                scalar_regs.remove(&dst);
                keep[i] = false;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(dst)
                    {
                        keep[k] = false;
                    }
                }
                // A local-to-same-local copy produced by forwarding is a
                // no-op.
                if use_sites.len() == 1 {
                    let j = use_sites[0].0;
                    if self.insts[j].op == CoreOp::StoreLocal
                        && self.insts[j].a == LirOperand::Local(local)
                        && self.insts[j].b == LirOperand::Register(local16)
                    {
                        keep[j] = false;
                    }
                }
                changed = true;
            }

            // Rule 2: fold an operation result directly into the local slot
            // of its STORE_LOCAL. For scalar results, later straight-line
            // uses in the same block can read the local register directly.
            for i in 0..len {
                if !keep[i] || !is_local_foldable_producer(self.insts[i].op) {
                    continue;
                }
                let LirOperand::Register(dst) = self.insts[i].a else {
                    continue;
                };
                if dst < self.local_count {
                    continue;
                }
                let mut use_sites: Vec<(usize, bool, bool)> = Vec::new();
                let mut store_site: Option<(usize, LocalId)> = None;
                let mut ok = true;
                for j in 0..len {
                    if !keep[j] || j == i {
                        continue;
                    }
                    let inst = &self.insts[j];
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
                    if !scalar_regs.contains(&dst) {
                        continue;
                    }
                    if extra_uses.iter().any(|&(j, _, _)| {
                        j <= store_index
                            || matches!(
                                self.insts[j].op,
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
                    &referenced_labels,
                    i,
                    max_use,
                    true,
                ) {
                    continue;
                }
                let mut intervening_ok = true;
                if has_extra {
                    for k in (i + 1)..store_index {
                        if !keep[k] {
                            continue;
                        }
                        let k_inst = &self.insts[k];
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
                        if !keep[k] {
                            continue;
                        }
                        let k_inst = &self.insts[k];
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
                        if keep[k] && self.inst_clobbers_local(&self.insts[k], local.0) {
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
                            let inst = self.insts[j].clone();
                            if self.rewrite_inst_descriptor_uses(&inst, dst, local.0) == 0 {
                                rewritten_ok = false;
                                break;
                            }
                        }
                        if direct_site
                            && rewrite_inst_direct_reads(&mut self.insts[j], dst, local.0) == 0
                        {
                            rewritten_ok = false;
                            break;
                        }
                    }
                    if !rewritten_ok {
                        continue;
                    }
                }
                scalar_regs.remove(&dst);
                self.insts[i].a = LirOperand::Register(local.0);
                keep[store_index] = false;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(dst)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }
            // Rule 2b: fold a loop-iteration item temp directly into the
            // local target when the only use is the immediately following
            // STORE_LOCAL target bind.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::ForNext {
                    continue;
                }
                let LirOperand::ForDesc(desc_idx) = self.insts[i].b else {
                    continue;
                };
                let Some(item) = self
                    .for_descs
                    .get(desc_idx as usize)
                    .and_then(|desc| desc.item_register())
                else {
                    continue;
                };
                if item < self.local_count {
                    continue;
                }
                let mut total_uses = 0usize;
                let mut use_site: Option<usize> = None;
                for j in 0..len {
                    if !keep[j] || j == i {
                        continue;
                    }
                    let inst = &self.insts[j];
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
                        &referenced_labels,
                        i,
                        j,
                        true,
                    )
                {
                    continue;
                }
                let store = &self.insts[j];
                if store.op != CoreOp::StoreLocal || store.b != LirOperand::Register(item) {
                    continue;
                }
                let LirOperand::Local(local) = store.a else {
                    continue;
                };
                let mut intervening_ok = true;
                for k in (i + 1)..j {
                    if !keep[k] {
                        continue;
                    }
                    let inst = &self.insts[k];
                    let is_safe_load = inst.op == CoreOp::LoadConst
                        || (inst.op == CoreOp::LoadLocal
                            && self.forwardable_loads.contains(&k)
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
                match self.for_descs.get_mut(desc_idx as usize) {
                    Some(ForDesc::IterNext { item: item_reg, .. })
                    | Some(ForDesc::RangeNext { item: item_reg, .. }) => {
                        *item_reg = local.0;
                    }
                    _ => continue,
                }
                keep[j] = false;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(item)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }
            // Rule M3: collapse adjacent register moves through a
            // single-use intermediate register.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::MoveReg {
                    continue;
                }
                let (LirOperand::Register(mid), LirOperand::Register(src)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if mid < self.local_count {
                    continue;
                }
                let Some(j) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[j].op != CoreOp::MoveReg
                    || self.insts[j].b != LirOperand::Register(mid)
                {
                    continue;
                }
                let LirOperand::Register(dst) = self.insts[j].a else {
                    continue;
                };
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    j,
                    true,
                ) {
                    continue;
                }
                let mut other_use = false;
                for k in 0..len {
                    if !keep[k] || k == i || k == j {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                let src_scalar = scalar_regs.contains(&src);
                scalar_regs.remove(&mid);
                scalar_regs.remove(&dst);
                if src_scalar {
                    scalar_regs.insert(dst);
                }
                self.insts[i].a = LirOperand::Register(dst);
                keep[j] = false;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(mid)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }            // Rule B: reuse an earlier identical pure-scalar builtin call
            // when its local arguments are untouched and no mutating or
            // safepoint operation intervenes.
            for i in 0..len {
                if !keep[i] {
                    continue;
                }
                let LirOperand::Register(dst_i) = self.insts[i].a else {
                    continue;
                };
                if dst_i < self.local_count || !scalar_regs.contains(&dst_i) {
                    continue;
                }
                let Some((desc_i, args_i)) = self.pure_scalar_builtin_call(&self.insts[i])
                else {
                    continue;
                };
                for j in (i + 1)..len {
                    if !keep[j] {
                        continue;
                    }
                    let LirOperand::Register(dst_j) = self.insts[j].a else {
                        continue;
                    };
                    if dst_j < self.local_count
                        || dst_j == dst_i
                        || !scalar_regs.contains(&dst_j)
                    {
                        continue;
                    }
                    let Some((desc_j, args_j)) = self.pure_scalar_builtin_call(&self.insts[j])
                    else {
                        continue;
                    };
                    if args_j != args_i
                        || !args_i.iter().all(|arg| {
                            matches!(arg, LirValue::Reg(reg) if *reg < self.local_count)
                        })
                        || self.calls.get(desc_i) != self.calls.get(desc_j)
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
                        if self.function.captured_locals.contains(&LocalId(reg)) {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        continue;
                    }
                    for k in (i + 1)..j {
                        if !keep[k] {
                            continue;
                        }
                        let inst = &self.insts[k];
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
                    for k in 0..len {
                        if !keep[k] || k == j {
                            continue;
                        }
                        let inst = &self.insts[k];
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
                        &referenced_labels,
                        i,
                        max_use,
                        true,
                    ) {
                        continue;
                    }
                    let mut dst_conflict = false;
                    for k in (i + 1)..=max_use {
                        if !keep[k] || k == j {
                            continue;
                        }
                        let inst = &self.insts[k];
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
                            let inst = self.insts[k].clone();
                            if self.rewrite_inst_descriptor_uses(&inst, dst_j, dst_i) == 0 {
                                rewritten_ok = false;
                                break;
                            }
                        }
                        if direct_site
                            && rewrite_inst_direct_reads(&mut self.insts[k], dst_j, dst_i) == 0
                        {
                            rewritten_ok = false;
                            break;
                        }
                    }
                    if !rewritten_ok {
                        continue;
                    }
                    scalar_regs.remove(&dst_j);
                    keep[j] = false;
                    changed = true;
                }
            }

            // Rule M2: retarget a single-use producer temp directly into a
            // local-register destination consumed by MOVE_REG.
            for i in 0..len {
                if !keep[i]
                    || !is_simple_register_producer(self.insts[i].op)
                    || self.insts[i].op == CoreOp::LoadNone
                {
                    continue;
                }
                let LirOperand::Register(dst) = self.insts[i].a else {
                    continue;
                };
                if dst < self.local_count {
                    continue;
                }
                let mut total_uses = 0usize;
                let mut move_pos: Option<(usize, Register)> = None;
                let mut ok = true;
                for j in 0..len {
                    if !keep[j] || j == i {
                        continue;
                    }
                    let inst = &self.insts[j];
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
                        if local >= self.local_count {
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
                    &referenced_labels,
                    i,
                    move_index,
                    true,
                ) {
                    continue;
                }
                let mut intervening_conflict = false;
                for k in (i + 1)..move_index {
                    if !keep[k] {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                scalar_regs.remove(&dst);
                self.insts[i].a = LirOperand::Register(local);
                keep[move_index] = false;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(dst)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }
            // Rule N: a numeric-only operation borrows its operand temps and
            // succeeds only for Number values, so clearing an operand temp
            // right afterwards cannot release an owned value; on error the
            // clear is not reached. Drop the redundant clear.
            for i in 1..len {
                if !keep[i] || self.insts[i].op != CoreOp::LoadNone {
                    continue;
                }
                let LirOperand::Register(reg) = self.insts[i].a else {
                    continue;
                };
                if reg < self.local_count {
                    continue;
                }
                let Some(prev) = (0..i).rev().find(|&k| keep[k]) else {
                    continue;
                };
                let prev_op = self.insts[prev].op;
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
                    || inst_direct_read_count(&self.insts[prev], reg) == 0
                {
                    continue;
                }
                if scalar_if_success {
                    let prev_inst = &self.insts[prev];
                    let cleared = LirOperand::Register(reg);
                    let other = if prev_inst.b == cleared && prev_inst.c != cleared {
                        prev_inst.c
                    } else if prev_inst.c == cleared && prev_inst.b != cleared {
                        prev_inst.b
                    } else {
                        continue;
                    };
                    if !self.operand_is_known_scalar(other, &scalar_regs) {
                        continue;
                    }
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    prev,
                    i,
                    true,
                ) {
                    continue;
                }
                keep[i] = false;
                changed = true;
            }
            // Rule A: redirect an AWAIT result register straight into the
            // local/register destination of a following single-use MOVE_REG,
            // updating its await metadata and dropping the move.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::Await {
                    continue;
                }
                let LirOperand::Register(tmp) = self.insts[i].a else {
                    continue;
                };
                if tmp < self.local_count {
                    continue;
                }
                let Some(meta_index) = self.await_metas.iter().position(|meta| {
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
                for k in 0..len {
                    if !keep[k] || k == i {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                    if !keep[k] {
                        continue;
                    }
                    let inst = &self.insts[k];
                    if inst_direct_read_count(inst, dst) > 0
                        || self.inst_descriptor_use_count(inst, dst) > 0
                        || self.inst_writes_reg(inst, dst)
                        || (dst < self.local_count
                            && self.inst_clobbers_local(inst, dst))
                    {
                        intervening_conflict = true;
                        break;
                    }
                }
                if intervening_conflict {
                    continue;
                }
                self.insts[i].a = LirOperand::Register(dst);
                self.await_metas[meta_index].result_register = dst;
                let tmp_scalar = scalar_regs.remove(&tmp);
                scalar_regs.remove(&dst);
                if tmp_scalar {
                    scalar_regs.insert(dst);
                }
                keep[move_index] = false;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(tmp)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }
            // Rule X: fold a CALL immediately followed by clearing its
            // otherwise-unused result register into the call descriptor's
            // discard flag (runtime drops the result instead of writing it).
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::Call {
                    continue;
                }
                let (LirOperand::Register(dst), LirOperand::CallDesc(desc_idx)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if dst < self.local_count {
                    continue;
                }
                let Some(j) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[j].op != CoreOp::LoadNone
                    || self.insts[j].a != LirOperand::Register(dst)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    j,
                    true,
                ) {
                    continue;
                }
                let mut used_elsewhere = false;
                for k in 0..len {
                    if !keep[k] || k == i || k == j {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                let Some(desc) = self.calls.get_mut(desc_idx as usize) else {
                    continue;
                };
                desc.discard = true;
                scalar_regs.remove(&dst);
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(dst)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }
            // Rule S: STORE_LOCAL local <- temp followed by clearing the
            // temp is a single MOVE_REG out of the temp into the local slot.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::StoreLocal {
                    continue;
                }
                let (LirOperand::Local(local), LirOperand::Register(src)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if src < self.local_count
                    || local.0 >= self.local_count
                    || local.0 == src
                {
                    continue;
                }
                let Some(clear_index) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[clear_index].op != CoreOp::LoadNone
                    || self.insts[clear_index].a != LirOperand::Register(src)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    clear_index,
                    true,
                ) {
                    continue;
                }
                scalar_regs.remove(&src);
                self.insts[i].op = CoreOp::MoveReg;
                self.insts[i].a = LirOperand::Register(local.0);
                self.insts[i].b = LirOperand::Register(src);
                keep[clear_index] = false;
                changed = true;
            }

            // Rule C: a constant bool store immediately feeding a
            // JUMP_IF_FALSE on the same register has a statically known
            // branch direction.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::LoadConst {
                    continue;
                }
                let (LirOperand::Register(reg), LirOperand::Const(id)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                let Some(Value::Bool(value)) = self.function.constants.get(id.index()) else {
                    continue;
                };
                let value = *value;
                let Some(j) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[j].op != CoreOp::JumpIfFalse
                    || self.insts[j].a != LirOperand::Register(reg)
                    || self.insts[j].target.is_none()
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    j,
                    true,
                ) {
                    continue;
                }
                if value {
                    keep[j] = false;
                } else {
                    self.insts[j].op = CoreOp::Jump;
                    self.insts[j].a = LirOperand::None;
                    self.insts[j].b = LirOperand::None;
                    self.insts[j].c = LirOperand::None;
                }
                changed = true;
            }
            // Rule Y: TRUTHY feeding a branch on its result is redundant when
            // JUMP_IF_FALSE can test the original value directly. Retarget a
            // fresh temporary destination; in-place forms require a proven
            // scalar source so dropping the overwrite cannot change ownership.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::Truthy {
                    continue;
                }
                let (LirOperand::Register(dst), LirOperand::Register(src)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                let Some(j) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[j].op != CoreOp::JumpIfFalse
                    || self.insts[j].a != LirOperand::Register(dst)
                    || self.insts[j].target.is_none()
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    j,
                    true,
                ) {
                    continue;
                }
                if dst < self.local_count {
                    continue;
                }
                let mut used_elsewhere = false;
                for k in 0..len {
                    if !keep[k] || k == i || k == j {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                    self.insts[j].a = LirOperand::Register(src);
                    scalar_regs.remove(&dst);
                } else {
                    self.insts[j].consume |= 1;
                    scalar_regs.remove(&dst);
                }
                keep[i] = false;
                changed = true;
            }
            // Rule BP: BIND_PATTERN immediately after a successful
            // TEST_PATTERN of the same pattern and local value repeats the
            // bindings that TEST_PATTERN already performed.
            for j in 0..len {
                if !keep[j] || self.insts[j].op != CoreOp::BindPattern {
                    continue;
                }
                let (LirOperand::PatternDesc(pattern), LirOperand::Register(value_reg)) =
                    (self.insts[j].a, self.insts[j].b)
                else {
                    continue;
                };
                if value_reg >= self.local_count {
                    continue;
                }
                let Some(branch) = (0..j).rev().find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[branch].op != CoreOp::JumpIfFalse {
                    continue;
                }
                let Some(test) = (0..branch).rev().find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[test].op != CoreOp::TestPattern
                    || self.insts[test].a != LirOperand::PatternDesc(pattern)
                    || self.insts[test].b != LirOperand::Register(value_reg)
                    || self.insts[branch].a != self.insts[test].c
                {
                    continue;
                }
                let Some(desc) = self.patterns.get(pattern as usize) else {
                    continue;
                };
                if pattern_binds_register(desc, value_reg) {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    test,
                    j,
                    true,
                ) {
                    continue;
                }
                keep[j] = false;
                changed = true;
            }            // Rule MC: fold a METHOD_CALL immediately followed by clearing
            // its otherwise-unused temporary result into the descriptor's
            // discard flag.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::MethodCall {
                    continue;
                }
                let (LirOperand::Register(dst), LirOperand::MethodDesc(desc_idx)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if dst < self.local_count {
                    continue;
                }
                let mut desc_uses = 0usize;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::MethodCall
                        && self.insts[k].b == LirOperand::MethodDesc(desc_idx)
                    {
                        desc_uses += 1;
                    }
                }
                if desc_uses != 1 {
                    continue;
                }
                let Some(j) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[j].op != CoreOp::LoadNone
                    || self.insts[j].a != LirOperand::Register(dst)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    j,
                    true,
                ) {
                    continue;
                }
                let mut used_elsewhere = false;
                for k in 0..len {
                    if !keep[k] || k == i || k == j {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                let Some(desc) = self.methods.get_mut(desc_idx as usize) else {
                    continue;
                };
                desc.discard = true;
                scalar_regs.remove(&dst);
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(dst)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }
            // Rule G: fold a GET_INDEX or GET_ATTR immediately followed by
            // clearing its temporary base register into the descriptor's
            // consume_base flag.
            for i in 0..len {
                if !keep[i] {
                    continue;
                }
                let op = self.insts[i].op;
                if op != CoreOp::GetIndex && op != CoreOp::GetAttr {
                    continue;
                }
                let LirOperand::Register(base) = self.insts[i].b else {
                    continue;
                };
                if base < self.local_count {
                    continue;
                }
                if self.insts[i].a == LirOperand::Register(base) {
                    continue;
                }
                let desc_operand = self.insts[i].c;
                let desc_idx = match desc_operand {
                    LirOperand::IndexDesc(index) | LirOperand::AttrDesc(index) => index,
                    _ => continue,
                };
                let mut desc_uses = 0usize;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == op
                        && self.insts[k].c == desc_operand
                    {
                        desc_uses += 1;
                    }
                }
                if desc_uses != 1 {
                    continue;
                }
                let mut clear_indices = Vec::new();
                for k in (i + 1)..len {
                    if !keep[k] {
                        continue;
                    }
                    if self.insts[k].op != CoreOp::LoadNone {
                        break;
                    }
                    if self.insts[k].a == LirOperand::Register(base) {
                        clear_indices.push(k);
                    }
                }
                if clear_indices.is_empty() {
                    continue;
                }
                if clear_indices.iter().any(|&k| {
                    has_referenced_label_between(
                        &self.labels,
                        &referenced_labels,
                        i,
                        k,
                        true,
                    )
                }) {
                    continue;
                }
                let desc_slot = desc_idx as usize;
                let already = match op {
                    CoreOp::GetIndex => self
                        .index_descs
                        .get(desc_slot)
                        .is_some_and(|desc| desc.consume_base),
                    CoreOp::GetAttr => self
                        .attr_descs
                        .get(desc_slot)
                        .is_some_and(|desc| desc.consume_base),
                    _ => false,
                };
                if already {
                    continue;
                }
                match op {
                    CoreOp::GetIndex => {
                        if let Some(desc) = self.index_descs.get_mut(desc_slot) {
                            desc.consume_base = true;
                        }
                    }
                    CoreOp::GetAttr => {
                        if let Some(desc) = self.attr_descs.get_mut(desc_slot) {
                            desc.consume_base = true;
                        }
                    }
                    _ => {}
                }
                scalar_regs.remove(&base);
                for k in clear_indices {
                    keep[k] = false;
                }
                changed = true;
            }            // Rule Z: returning a freshly loaded constant none is RETURN_NONE.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::LoadConst {
                    continue;
                }
                let (LirOperand::Register(reg), LirOperand::Const(id)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if !matches!(
                    self.function.constants.get(id.index()),
                    Some(Value::None)
                ) {
                    continue;
                }
                let Some(j) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[j].op != CoreOp::Return
                    || self.insts[j].a != LirOperand::Register(reg)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    j,
                    true,
                ) {
                    continue;
                }
                keep[i] = false;
                self.insts[j].op = CoreOp::ReturnNone;
                self.insts[j].a = LirOperand::None;
                self.insts[j].b = LirOperand::None;
                self.insts[j].c = LirOperand::None;
                changed = true;
            }            // Rule AP: ASSIGN_PLACE already transfers temporary place/value
            // operands through core_value_take_operand, so a following clear
            // of one of those temporary registers is redundant.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::AssignPlace {
                    continue;
                }
                let LirOperand::AssignDesc(desc_idx) = self.insts[i].a else {
                    continue;
                };
                let Some(desc) = self.assigns.get(desc_idx as usize) else {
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
                for k in (i + 1)..len {
                    if !keep[k] {
                        continue;
                    }
                    if self.insts[k].op != CoreOp::LoadNone {
                        break;
                    }
                    let LirOperand::Register(clear_reg) = self.insts[k].a else {
                        break;
                    };
                    if clear_reg < self.local_count
                        || !consumed_regs.contains(&clear_reg)
                    {
                        break;
                    }
                    if has_referenced_label_between(
                        &self.labels,
                        &referenced_labels,
                        i,
                        k,
                        true,
                    ) {
                        break;
                    }
                    scalar_regs.remove(&clear_reg);
                    keep[k] = false;
                    changed = true;
                }
            }
            // Rule T2: with no in-frame handlers/finally, clears before a
            // terminal throw/no-match only delay register drops until the
            // frame is unwound immediately by that instruction.
            if self.handlers.is_empty() && self.finally_descs.is_empty() {
                for i in 0..len {
                    if !keep[i] {
                        continue;
                    }
                    let op = self.insts[i].op;
                    if op != CoreOp::Throw && op != CoreOp::NoMatch {
                        continue;
                    }
                    let protected_reg = match self.insts[i].a {
                        LirOperand::Register(reg) => Some(reg),
                        _ => None,
                    };
                    for k in (0..i).rev() {
                        if !keep[k] {
                            continue;
                        }
                        if self.insts[k].op != CoreOp::LoadNone {
                            break;
                        }
                        let LirOperand::Register(reg) = self.insts[k].a else {
                            break;
                        };
                        if Some(reg) == protected_reg || reg < self.local_count {
                            break;
                        }
                        keep[k] = false;
                        scalar_regs.remove(&reg);
                        changed = true;
                    }
                }
            }            // Rule T: clears immediately before a RETURN only release register
            // values that RETURN's frame teardown releases moments later. They
            // are unobservable unless they clear the returned register itself.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::Return {
                    continue;
                }
                let LirOperand::Register(return_reg) = self.insts[i].a else {
                    continue;
                };
                for k in (0..i).rev() {
                    if !keep[k] {
                        continue;
                    }
                    if self.insts[k].op != CoreOp::LoadNone {
                        break;
                    }
                    if self.insts[k].a == LirOperand::Register(return_reg) {
                        break;
                    }
                    keep[k] = false;
                    changed = true;
                }
            }
            // Rule R1: retarget `MOVE_REG dst <- src; RETURN dst` directly at
            // src when dst is otherwise dead and RETURN has no alternate entry.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::MoveReg {
                    continue;
                }
                let (LirOperand::Register(dst), LirOperand::Register(src)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if dst < self.local_count || dst == src {
                    continue;
                }
                let Some(j) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[j].op != CoreOp::Return || self.insts[j].a != LirOperand::Register(dst)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    j,
                    true,
                ) {
                    continue;
                }
                let mut used_elsewhere = false;
                for k in 0..len {
                    if !keep[k] || k == i || k == j {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                scalar_regs.remove(&dst);
                self.insts[j].a = LirOperand::Register(src);
                keep[i] = false;
                changed = true;
            }
            // Rule 3: remove self local stores.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::StoreLocal {
                    continue;
                }
                if let (LirOperand::Local(local), LirOperand::Register(reg)) =
                    (self.insts[i].a, self.insts[i].b)
                {
                    if local.0 == reg {
                        keep[i] = false;
                        changed = true;
                    }
                }
            }
            // Rule 0c: fold `TRUTHY dst <- src; LOAD_NONE src` into an
            // in-place `TRUTHY src <- src` when the source is otherwise dead
            // and no other instruction reads `dst` before the conversion.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::Truthy {
                    continue;
                }
                let (LirOperand::Register(dst), LirOperand::Register(src)) =
                    (self.insts[i].a, self.insts[i].b)
                else {
                    continue;
                };
                if dst == src || dst < self.local_count || src < self.local_count {
                    continue;
                }
                let Some(j) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[j].op != CoreOp::LoadNone || self.insts[j].a != LirOperand::Register(src)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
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
                for k in 0..len {
                    if !keep[k] || k == i || k == j {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                scalar_regs.remove(&dst);
                scalar_regs.insert(src);
                self.insts[i].a = LirOperand::Register(src);
                self.insts[i].b = LirOperand::Register(src);
                for k in 0..len {
                    if !keep[k] || k == i {
                        continue;
                    }
                    let direct = inst_direct_read_count(&self.insts[k], dst);
                    if direct > 0 {
                        rewrite_inst_direct_reads(&mut self.insts[k], dst, src);
                    }
                    let desc = self.inst_descriptor_use_count(&self.insts[k], dst);
                    if desc > 0 {
                        let inst = self.insts[k].clone();
                        self.rewrite_inst_descriptor_uses(&inst, dst, src);
                    }
                }
                keep[j] = false;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(dst)
                    {
                        keep[k] = false;
                    }
                }
                changed = true;
            }
            // Rule 0d: reuse a dead temporary operand register as the binary
            // operation's result register when that operand is cleared by the
            // immediately following instruction, eliminating the clear.
            for i in 0..len {
                if !keep[i] || !is_aliasable_binary_result_op(self.insts[i].op) {
                    continue;
                }
                let LirOperand::Register(dst) = self.insts[i].a else {
                    continue;
                };
                if dst < self.local_count {
                    continue;
                }
                let Some(j) = (i + 1..len).find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[j].op != CoreOp::LoadNone {
                    continue;
                }
                let LirOperand::Register(src) = self.insts[j].a else {
                    continue;
                };
                if src == dst || src < self.local_count {
                    continue;
                }
                if self.insts[i].b != LirOperand::Register(src)
                    && self.insts[i].c != LirOperand::Register(src)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &referenced_labels,
                    i,
                    j,
                    true,
                ) {
                    continue;
                }
                let mut src_reads = 0usize;
                let mut src_written_after = false;
                let mut dst_store_use = false;
                for k in 0..len {
                    if !keep[k] || k == i || k == j {
                        continue;
                    }
                    let inst = &self.insts[k];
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
                let dst_scalar = scalar_regs.remove(&dst);
                scalar_regs.remove(&src);
                if dst_scalar {
                    scalar_regs.insert(src);
                }
                self.insts[i].a = LirOperand::Register(src);
                for k in 0..len {
                    if !keep[k] || k == i {
                        continue;
                    }
                    if self.insts[k].op == CoreOp::LoadNone
                        && self.insts[k].a == LirOperand::Register(dst)
                    {
                        self.insts[k].a = LirOperand::Register(src);
                        continue;
                    }
                    let direct = inst_direct_read_count(&self.insts[k], dst);
                    if direct > 0 {
                        rewrite_inst_direct_reads(&mut self.insts[k], dst, src);
                    }
                    let desc = self.inst_descriptor_use_count(&self.insts[k], dst);
                    if desc > 0 {
                        let inst = self.insts[k].clone();
                        self.rewrite_inst_descriptor_uses(&inst, dst, src);
                    }
                }
                keep[j] = false;
                changed = true;
            }
            // Rule BC: fold an immediately following clear of a temporary
            // binary/unary operand into the instruction's consume mask.
            for i in 0..len {
                if !keep[i] {
                    continue;
                }
                let op = self.insts[i].op;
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
                let b_reg = match self.insts[i].b {
                    LirOperand::Register(reg) => Some(reg),
                    _ => None,
                };
                let c_reg = if is_binary {
                    match self.insts[i].c {
                        LirOperand::Register(reg) => Some(reg),
                        _ => None,
                    }
                } else {
                    None
                };
                if b_reg.is_none() && c_reg.is_none() {
                    continue;
                }
                let mut consume = self.insts[i].consume;
                let mut removed_any = false;
                for k in (i + 1)..len {
                    if !keep[k] {
                        continue;
                    }
                    if self.insts[k].op != CoreOp::LoadNone {
                        break;
                    }
                    let LirOperand::Register(clear_reg) = self.insts[k].a else {
                        break;
                    };
                    let mut bits = 0u8;
                    if b_reg == Some(clear_reg) && (consume & 1) == 0 {
                        bits |= 1;
                    }
                    if is_binary && c_reg == Some(clear_reg) && (consume & 2) == 0 {
                        bits |= 2;
                    }
                    if bits == 0 || clear_reg < self.local_count {
                        break;
                    }
                    if has_referenced_label_between(
                        &self.labels,
                        &referenced_labels,
                        i,
                        k,
                        true,
                    ) {
                        break;
                    }
                    consume |= bits;
                    keep[k] = false;
                    removed_any = true;
                }
                if !removed_any {
                    continue;
                }
                self.insts[i].consume = consume;
                if consume & 1 != 0 {
                    if let Some(reg) = b_reg {
                        scalar_regs.remove(&reg);
                    }
                }
                if consume & 2 != 0 {
                    if let Some(reg) = c_reg {
                        scalar_regs.remove(&reg);
                    }
                }
                changed = true;
            }            // Rule 0e: remove a duplicate immediate clear of the same
            // register (the register is already empty).
            for i in 1..len {
                if !keep[i] {
                    continue;
                }
                if self.insts[i].op != CoreOp::LoadNone {
                    continue;
                }
                let Some(prev) = (0..i).rev().find(|&k| keep[k]) else {
                    continue;
                };
                if self.insts[prev].op == CoreOp::LoadNone
                    && self.insts[prev].a == self.insts[i].a
                    && !has_referenced_label_between(
                        &self.labels,
                        &referenced_labels,
                        prev,
                        i,
                        true,
                    )
                {
                    keep[i] = false;
                    changed = true;
                }
            }
            // Rule J1: thread control-flow targets through unconditional
            // JUMP trampolines.
            for i in 0..len {
                if !keep[i] {
                    continue;
                }
                if !matches!(
                    self.insts[i].op,
                    CoreOp::Jump
                        | CoreOp::JumpIfFalse
                        | CoreOp::JumpIfBound
                        | CoreOp::LoopJump
                ) {
                    continue;
                }
                let Some(original_target) = self.insts[i].target else {
                    continue;
                };
                let mut target = original_target;
                let mut steps = 0usize;
                loop {
                    let Some(Some(position)) = self.labels.get(target.index()).copied() else {
                        break;
                    };
                    let Some(position) = next_kept_at_or_after(&keep, position as usize) else {
                        break;
                    };
                    if position >= len || !keep[position] {
                        break;
                    }
                    if self.insts[position].op != CoreOp::Jump {
                        break;
                    }
                    let Some(next) = self.insts[position].target else {
                        break;
                    };
                    if next == target || steps >= 64 {
                        break;
                    }
                    target = next;
                    steps += 1;
                }
                if target != original_target {
                    self.insts[i].target = Some(target);
                    changed = true;
                }
            }
            // Rule J0: drop an unconditional JUMP whose target is the next
            // kept instruction (fallthrough reaches the same place).
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::Jump {
                    continue;
                }
                let Some(label) = self.insts[i].target else {
                    continue;
                };
                let Some(Some(position)) = self.labels.get(label.index()).copied() else {
                    continue;
                };
                let Some(target_pos) = next_kept_at_or_after(&keep, position as usize) else {
                    continue;
                };
                let Some(next_pos) = next_kept_at_or_after(&keep, i + 1) else {
                    continue;
                };
                if target_pos == next_pos {
                    keep[i] = false;
                    changed = true;
                }
            }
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
                            next_kept_at_or_after(&keep, position as usize)
                        {
                            protected_positions.insert(effective);
                        }
                    }
                }
                let mut prev_unconditional = false;
                for i in 0..len {
                    if !keep[i] {
                        continue;
                    }
                    let has_label = protected_positions.contains(&i);
                    if prev_unconditional && !has_label {
                        keep[i] = false;
                        changed = true;
                        continue;
                    }
                    prev_unconditional = matches!(
                        self.insts[i].op,
                        CoreOp::Jump
                            | CoreOp::LoopJump
                            | CoreOp::Return
                            | CoreOp::ReturnNone
                            | CoreOp::Throw
                            | CoreOp::NoMatch
                    );
                }
            }
            if changed {
                continue;
            }
            // Rule F: a FORMAT immediately followed by clears of its temporary
            // value operands can consume those operands directly, dropping the
            // clears. Only the last occurrence of a repeated operand is
            // consumed and only when no non-clear instruction intervenes and
            // no control-flow label sits between the format and the clears.
            for i in 0..len {
                if !keep[i] || self.insts[i].op != CoreOp::Format {
                    continue;
                }
                let LirOperand::FormatDesc(desc_idx) = self.insts[i].b else {
                    continue;
                };
                let mut desc_uses = 0usize;
                for k in 0..len {
                    if keep[k]
                        && self.insts[k].op == CoreOp::Format
                        && self.insts[k].b == LirOperand::FormatDesc(desc_idx)
                    {
                        desc_uses += 1;
                    }
                }
                if desc_uses != 1 {
                    continue;
                }
                let format_dst = match self.insts[i].a {
                    LirOperand::Register(dst) => dst,
                    _ => continue,
                };
                let Some(desc) = self.format_descs.get(desc_idx as usize) else {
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
                        if *reg >= self.local_count {
                            last_part.insert(*reg, part_index);
                        }
                    }
                }
                if last_part.is_empty() {
                    continue;
                }
                let mut run_end = i + 1;
                while run_end < len {
                    if !keep[run_end] {
                        run_end += 1;
                        continue;
                    }
                    if self.insts[run_end].op != CoreOp::LoadNone {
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
                            keep[k]
                                && self.insts[k].op == CoreOp::LoadNone
                                && self.insts[k].a == LirOperand::Register(reg)
                        })
                        .collect();
                    if clear_indices.is_empty() {
                        continue;
                    }
                    let labels_safe = clear_indices.iter().all(|&k| {
                        !has_referenced_label_between(
                            &self.labels,
                            &referenced_labels,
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
                    if let Some(desc) = self.format_descs.get_mut(desc_idx as usize) {
                        desc.consume[part_index] = true;
                    }
                    scalar_regs.remove(&reg);
                }
                for k in clears_to_remove {
                    keep[k] = false;
                }
            }
            break;
        }

        if keep.iter().all(|&kept| kept) {
            return;
        }
        let mut write = 0usize;
        for read in 0..len {
            if keep[read] {
                if write != read {
                    self.insts.swap(read, write);
                    self.protected.swap(read, write);
                }
                write += 1;
            }
        }
        self.insts.truncate(write);
        self.protected.truncate(write);
        let new_len = write;
        if new_len == 0 {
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
        for read in 0..self.block_spans.len() {
            let mut span = self.block_spans[read];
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
                self.block_spans[write] = span;
                write += 1;
            }
        }
        self.block_spans.truncate(write);
        let mut write = 0usize;
        for read in 0..self.inline_ranges.len() {
            let mut range = self.inline_ranges[read];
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
                self.inline_ranges[write] = range;
                write += 1;
            }
        }
        self.inline_ranges.truncate(write);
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
            let label = self.block_labels[block_id.index()];
            let start =
                u32::try_from(self.insts.len()).map_err(|_| LowerError::DescriptorOverflow)?;
            self.place_label(label)?;
            self.current_init_locals.fill(0);
            let words = self.init_words;
            if let Some(src) = self
                .block_init_in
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
            if let Some(&plan_index) = self.block_next_plan.get(&block_id) {
                if pending_safepoint.is_some() {
                    return Err(LowerError::UnsupportedSafepointPlacement {
                        block: block_id,
                        index: block.insts.len(),
                    });
                }
                let plan = self.next_plans[plan_index].clone();
                self.emit_parallel_copies(plan.then_target, &plan.then_args)?;
                if next_block != Some(plan.then_target) {
                    let label = self.block_labels[plan.then_target.index()];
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
            let target_label = self.block_labels[target.index()];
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
        let plans = self.next_plans.clone();
        for plan in &plans {
            if plan.else_args.is_empty() {
                continue;
            }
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

        self.peephole_optimize();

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

        let mut function = LFunction {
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
        };
        compact_frame_registers(&mut function);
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
                            let else_label = self.block_labels[else_target.0.index()];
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
                        // Hidden range-state locals are only SSA carriers for
                        // FOR_PREPARE/FOR_NEXT; their loop state lives in the
                        // frame loop-state block, never in the local slot.
                        if !self.range_state_locals.contains_key(local) {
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
                SlotRef::Local(local) if self.range_state_locals.contains_key(local) => {}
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
                let _state_dst = first_result(0)?;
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
                let _ = plan.next_state;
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

/// Deterministic trace layout: start at entry and prefer a block's
/// unconditional target / branch-then target as the next contiguous block so
/// jumps can fall through. Remaining successors stay queued and unplaced
/// blocks are appended in original SSA order.
fn layout_block_order(blocks: &[Block], entry: BlockId) -> Vec<BlockId> {
    let n = blocks.len();
    let mut placed = vec![false; n];
    let mut order = Vec::with_capacity(n);
    let mut queue: VecDeque<BlockId> = VecDeque::new();
    if entry.index() < n {
        queue.push_back(entry);
    }
    while let Some(id) = queue.pop_front() {
        if id.index() >= n || placed[id.index()] {
            continue;
        }
        placed[id.index()] = true;
        order.push(id);
        let block = &blocks[id.index()];
        match &block.term {
            Terminator::Jump(target, _) => {
                if target.index() < n && !placed[target.index()] {
                    queue.push_front(*target);
                }
            }
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                if else_target.0.index() < n && !placed[else_target.0.index()] {
                    queue.push_back(else_target.0);
                }
                if then_target.0.index() < n && !placed[then_target.0.index()] {
                    queue.push_front(then_target.0);
                }
            }
            Terminator::Switch { cases, default, .. } => {
                for case in cases {
                    if case.target.index() < n && !placed[case.target.index()] {
                        queue.push_back(case.target);
                    }
                }
                if default.0.index() < n && !placed[default.0.index()] {
                    queue.push_front(default.0);
                }
            }
            Terminator::Await { resume, .. } => {
                if resume.0.index() < n && !placed[resume.0.index()] {
                    queue.push_front(resume.0);
                }
            }
            _ => {}
        }
    }
    for (index, was_placed) in placed.iter().enumerate() {
        if !was_placed {
            order.push(BlockId(index as u32));
        }
    }
    order
}

#[inline]
fn bitset_set(bits: &mut [u64], index: u16) {
    let index = index as usize;
    if index / 64 < bits.len() {
        bits[index / 64] |= 1u64 << (index % 64);
    }
}

#[inline]
fn bitset_has(bits: &[u64], index: u16) -> bool {
    let index = index as usize;
    bits.get(index / 64)
        .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
}

fn lower_const_is_scalar(value: &Value) -> bool {
    matches!(
        value,
        Value::Number(_)
            | Value::Bool(_)
            | Value::None
            | Value::Builtin(_)
            | Value::BuiltinRef(_)
            | Value::EnumType(_)
            | Value::RecordType(_)
    )
}

fn lower_operand_is_scalar(function: &CFunction, operand: Operand) -> bool {
    match operand {
        Operand::Const(id) => function
            .constants
            .get(id.index())
            .is_some_and(lower_const_is_scalar),
        Operand::Value(value) => function.value_class(value) == Some(ValueClass::Scalar),
    }
}

/// Local frame slots whose every store/load is statically scalar. Used only
/// as a peephole proof that a scalar-guaranteeing operation consumed a Number
/// operand (so a following temp clear is a no-op).
fn infer_scalar_local_registers(function: &CFunction) -> HashSet<Register> {
    let n = function.locals.len();
    let mut ok = vec![true; n];
    let mut has_store = vec![false; n];
    for param in &function.param_decls {
        if let Some(flag) = ok.get_mut(param.local.index()) {
            *flag = false;
        }
    }
    if let Some(self_slot) = infer_self_slot(function) {
        if let Some(flag) = ok.get_mut(self_slot.index()) {
            *flag = false;
        }
    }
    for local in &function.captured_locals {
        if let Some(flag) = ok.get_mut(local.index()) {
            *flag = false;
        }
    }
    for (index, decl) in function.locals.iter().enumerate() {
        if decl.name.starts_with('<') {
            ok[index] = false;
        }
    }
    for block in &function.blocks {
        for inst in &block.insts {
            match &inst.kind {
                InstKind::StoreSlot {
                    slot: SlotRef::Local(local),
                    value,
                } => {
                    if local.index() >= n {
                        continue;
                    }
                    has_store[local.index()] = true;
                    if !lower_operand_is_scalar(function, *value) {
                        ok[local.index()] = false;
                    }
                }
                InstKind::LoadSlot(SlotRef::Local(local)) => {
                    if local.index() >= n {
                        continue;
                    }
                    for &result in &inst.results {
                        if function.value_class(result) != Some(ValueClass::Scalar) {
                            ok[local.index()] = false;
                        }
                    }
                }
                InstKind::AssignPlace { place, value, op } => {
                    if let SlotRef::Local(local) = place.root {
                        if local.index() < n {
                            if place.segments.is_empty()
                                && op.is_none()
                                && lower_operand_is_scalar(function, *value)
                            {
                                has_store[local.index()] = true;
                            } else {
                                ok[local.index()] = false;
                            }
                        }
                    }
                }
                InstKind::MethodCall {
                    receiver: MethodReceiver::Place(place),
                    ..
                } => {
                    if let SlotRef::Local(local) = place.root {
                        if let Some(flag) = ok.get_mut(local.index()) {
                            *flag = false;
                        }
                    }
                }
                InstKind::IterPrepare { slot, .. } | InstKind::IterNext { slot } => {
                    if let Some(flag) = ok.get_mut(slot.index()) {
                        *flag = false;
                    }
                }
                InstKind::TestPattern { pattern, .. } | InstKind::BindPattern { pattern, .. } => {
                    if let Some(pattern) = function.patterns.get(pattern.index()) {
                        let mut bound = Vec::new();
                        collect_pattern_bound_locals(pattern, &mut |local| bound.push(local));
                        if let Pattern::Variant {
                            root: PatternHeadRoot::Slot(SlotRef::Local(local)),
                            ..
                        } = pattern
                        {
                            bound.push(local.0);
                        }
                        for local in bound {
                            if let Some(flag) = ok.get_mut(local as usize) {
                                *flag = false;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    (0..n)
        .filter(|&index| ok[index] && has_store[index])
        .map(|index| index as Register)
        .collect()
}
fn collect_pattern_bound_locals(pattern: &Pattern, out: &mut impl FnMut(u16)) {
    match pattern {
        Pattern::Bind(ValueTarget::Local(local)) => out(local.0),
        Pattern::List(items) => {
            for item in items {
                collect_pattern_bound_locals(item, out);
            }
        }
        Pattern::Variant { fields, .. } => {
            for (_, field) in fields {
                collect_pattern_bound_locals(field, out);
            }
        }
        _ => {}
    }
}

fn for_each_ssa_inst_def_local(
    inst: &Inst,
    function: &CFunction,
    mut out: impl FnMut(u16),
) {
    match &inst.kind {
        InstKind::StoreSlot {
            slot: SlotRef::Local(local),
            ..
        } => out(local.0),
        InstKind::AssignPlace { place, .. } => {
            if let SlotRef::Local(local) = place.root {
                out(local.0);
            }
        }
        InstKind::BindPattern { pattern, .. } => {
            if let Some(pattern) = function.patterns.get(pattern.index()) {
                collect_pattern_bound_locals(pattern, &mut out);
            }
        }
        _ => {}
    }
}

/// Must-initialized local-slot analysis over the SSA CFG, stored as a flat
/// bitset matrix (one u64 word group per block; the returned buffer has
/// three matrix regions for in/out/scratch work). Used only to gate load
/// forwarding: a LoadLocal proved initialized by this analysis cannot raise
/// the uninitialized-local diagnostic, so rewriting its single use to read
/// the local register directly preserves exact error semantics.
fn write_entry_initialized(slice: &mut [u64], function: &CFunction) {
    slice.fill(0);
    if let Some(self_slot) = infer_self_slot(function) {
        bitset_set(slice, self_slot.0);
    }
    for param in &function.param_decls {
        if !param.has_default && param.local.index() < function.locals.len() {
            bitset_set(slice, param.local.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn intersect_edge_state(
    dst: &mut [u64],
    in_states: &[u64],
    out_states: &[u64],
    from: usize,
    to: usize,
    is_error: bool,
    entry: usize,
    n: usize,
    words: usize,
) {
    if to == entry || to >= n {
        return;
    }
    let src = if is_error {
        &in_states[from * words..(from + 1) * words]
    } else {
        &out_states[from * words..(from + 1) * words]
    };
    let dst = &mut dst[to * words..(to + 1) * words];
    for word in 0..words {
        dst[word] &= src[word];
    }
}

fn compute_block_initialized_locals(function: &CFunction, words: usize) -> Vec<u64> {
    let n = function.blocks.len();
    if n == 0 {
        return Vec::new();
    }
    let matrix = n * words;
    let all_bits = u64::MAX;
    let mut states = vec![all_bits; 3 * matrix];
    let entry = function.entry.index();
    let entry_params: &[ValueId] = function
        .blocks
        .get(entry)
        .map(|block| block.params.as_slice())
        .unwrap_or(&[]);
    {
        let (in_states, rest) = states.split_at_mut(matrix);
        let (out_states, new_in) = rest.split_at_mut(matrix);
        if entry < n {
            write_entry_initialized(
                &mut in_states[entry * words..(entry + 1) * words],
                function,
            );
        }
        loop {
            out_states.copy_from_slice(in_states);
            for bi in 0..n {
                let state = &mut out_states[bi * words..(bi + 1) * words];
                for inst in &function.blocks[bi].insts {
                    let entry_param_store = bi == entry
                        && matches!(
                            &inst.kind,
                            InstKind::StoreSlot {
                                slot: SlotRef::Local(_),
                                value: Operand::Value(v),
                            } if entry_params.contains(v)
                        );
                    if entry_param_store {
                        continue;
                    }
                    for_each_ssa_inst_def_local(inst, function, |local| {
                        bitset_set(state, local);
                    });
                }
            }
            new_in.fill(all_bits);
            if entry < n {
                write_entry_initialized(
                    &mut new_in[entry * words..(entry + 1) * words],
                    function,
                );
            }
            for (bi, block) in function.blocks.iter().enumerate() {
                for inst in &block.insts {
                    if let Some(target) = inst.error_edge {
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            target.index(),
                            true,
                            entry,
                            n,
                            words,
                        );
                    }
                }
                match &block.term {
                    Terminator::Jump(target, _) => intersect_edge_state(
                        new_in,
                        in_states,
                        out_states,
                        bi,
                        target.index(),
                        false,
                        entry,
                        n,
                        words,
                    ),
                    Terminator::Branch {
                        then_target,
                        else_target,
                        ..
                    } => {
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            then_target.0.index(),
                            false,
                            entry,
                            n,
                            words,
                        );
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            else_target.0.index(),
                            false,
                            entry,
                            n,
                            words,
                        );
                    }
                    Terminator::Switch { cases, default, .. } => {
                        for case in cases {
                            intersect_edge_state(
                                new_in,
                                in_states,
                                out_states,
                                bi,
                                case.target.index(),
                                false,
                                entry,
                                n,
                                words,
                            );
                        }
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            default.0.index(),
                            false,
                            entry,
                            n,
                            words,
                        );
                    }
                    Terminator::Await {
                        resume, error_edge, ..
                    } => {
                        intersect_edge_state(
                            new_in,
                            in_states,
                            out_states,
                            bi,
                            resume.0.index(),
                            false,
                            entry,
                            n,
                            words,
                        );
                        if let Some(target) = error_edge {
                            intersect_edge_state(
                                new_in,
                                in_states,
                                out_states,
                                bi,
                                target.index(),
                                true,
                                entry,
                                n,
                                words,
                            );
                        }
                    }
                    Terminator::Return(_)
                    | Terminator::Flow { .. }
                    | Terminator::Throw { .. }
                    | Terminator::Unreachable => {}
                }
            }
            if new_in == in_states {
                break;
            }
            in_states.copy_from_slice(new_in);
        }
    }
    states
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
        PatternDesc::Wildcard | PatternDesc::Bind(_) | PatternDesc::Literal(_) => 0,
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
        PatternDesc::Wildcard | PatternDesc::Bind(_) | PatternDesc::Literal(_) => 0,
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

fn pattern_binds_register(pattern: &PatternDesc, reg: u16) -> bool {
    match pattern {
        PatternDesc::Bind(LirBindingTarget::Register(target)) => *target == reg,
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

fn mark_compact_reg(used: &mut BTreeSet<Register>, local_count: Register, reg: Register) {
    if reg >= local_count {
        used.insert(reg);
    }
}

fn mark_compact_value(used: &mut BTreeSet<Register>, local_count: Register, value: &LirValue) {
    if let LirValue::Reg(reg) = value {
        mark_compact_reg(used, local_count, *reg);
    }
}

fn mark_compact_place(used: &mut BTreeSet<Register>, local_count: Register, place: &PlaceDesc) {
    for segment in &place.segments {
        if let PlaceSegmentDesc::Index(value) = segment {
            mark_compact_value(used, local_count, value);
        }
    }
}

fn mark_compact_pattern(used: &mut BTreeSet<Register>, local_count: Register, pattern: &PatternDesc) {
    match pattern {
        PatternDesc::Bind(LirBindingTarget::Register(reg)) => {
            mark_compact_reg(used, local_count, *reg);
        }
        PatternDesc::List(items) => {
            for item in items {
                mark_compact_pattern(used, local_count, item);
            }
        }
        PatternDesc::Variant { resolved_head, fields, .. } => {
            if let Some(value) = resolved_head {
                mark_compact_value(used, local_count, value);
            }
            for (_, field) in fields {
                mark_compact_pattern(used, local_count, field);
            }
        }
        PatternDesc::Wildcard | PatternDesc::Bind(_) | PatternDesc::Literal(_) => {}
    }
}

fn mark_compact_construct_head(
    used: &mut BTreeSet<Register>,
    local_count: Register,
    head: &ConstructHeadDesc,
) {
    match head {
        ConstructHeadDesc::Value(value) => mark_compact_value(used, local_count, value),
        ConstructHeadDesc::Dotted { head, variant_selected, .. } => {
            mark_compact_value(used, local_count, head);
            mark_compact_value(used, local_count, variant_selected);
        }
    }
}

/// Drop unreferenced temporary frame slots and repack the remaining temps
/// densely above the lexical locals. Every actual register reference,
/// loop block, watermark boundary, and metadata slot is remapped with the
/// same monotonic slot map so cleanup ranges keep covering exactly the same
/// live registers. Locals/parameters/self slots never move.
fn compact_frame_registers(function: &mut LFunction) {
    let local_count = function.local_count;
    let mut used: BTreeSet<Register> = BTreeSet::new();

    for inst in &function.insts {
        if inst.op != CoreOp::ClearTemps {
            for operand in [inst.a, inst.b, inst.c] {
                if let LirOperand::Register(reg) = operand {
                    mark_compact_reg(&mut used, local_count, reg);
                }
            }
            if matches!(inst.op, CoreOp::ForPrepare | CoreOp::ForNext) {
                if let LirOperand::Register(base) = inst.a {
                    for offset in 0..4u16 {
                        if let Some(reg) = base.checked_add(offset) {
                            mark_compact_reg(&mut used, local_count, reg);
                        }
                    }
                }
            }
        }
    }
    for desc in &function.list_descs {
        for value in &desc.items {
            mark_compact_value(&mut used, local_count, value);
        }
    }
    for desc in &function.map_descs {
        for (key, value) in &desc.entries {
            mark_compact_value(&mut used, local_count, key);
            mark_compact_value(&mut used, local_count, value);
        }
    }
    for desc in &function.index_descs {
        mark_compact_value(&mut used, local_count, &desc.key);
    }
    for desc in &function.slice_descs {
        for value in [desc.start, desc.stop, desc.step].into_iter().flatten() {
            mark_compact_value(&mut used, local_count, &value);
        }
    }
    for desc in &function.format_descs {
        for part in &desc.parts {
            if let FormatPartDesc::Value(value) = part {
                mark_compact_value(&mut used, local_count, value);
            }
        }
    }
    for desc in &function.calls {
        mark_compact_value(&mut used, local_count, &desc.callee);
        for arg in &desc.args {
            mark_compact_value(&mut used, local_count, arg);
        }
        for (_, value) in &desc.kwargs {
            mark_compact_value(&mut used, local_count, value);
        }
    }
    for desc in &function.methods {
        match &desc.receiver {
            MethodReceiverDesc::Value(value) => mark_compact_value(&mut used, local_count, value),
            MethodReceiverDesc::Place(place) => mark_compact_place(&mut used, local_count, place),
        }
        for arg in &desc.args {
            mark_compact_value(&mut used, local_count, arg);
        }
        for (_, value) in &desc.kwargs {
            mark_compact_value(&mut used, local_count, value);
        }
    }
    for desc in &function.assigns {
        mark_compact_place(&mut used, local_count, &desc.place);
        mark_compact_value(&mut used, local_count, &desc.value);
    }
    for pattern in &function.patterns {
        mark_compact_pattern(&mut used, local_count, pattern);
    }
    for desc in &function.constructs {
        match desc {
            ConstructDesc::CheckHead { head } => mark_compact_value(&mut used, local_count, head),
            ConstructDesc::PrepareHead { head, variant_selected, .. } => {
                mark_compact_value(&mut used, local_count, head);
                mark_compact_reg(&mut used, local_count, *variant_selected);
            }
            ConstructDesc::Construct { head, fields } => {
                mark_compact_construct_head(&mut used, local_count, head);
                for (_, value) in fields {
                    mark_compact_value(&mut used, local_count, value);
                }
            }
        }
    }
    for target in &function.binding_targets {
        if let LirBindingTarget::Register(reg) = target {
            mark_compact_reg(&mut used, local_count, *reg);
        }
    }
    for desc in &function.for_descs {
        match desc {
            ForDesc::PrepareRange { start, stop, step } => {
                mark_compact_value(&mut used, local_count, start);
                mark_compact_value(&mut used, local_count, stop);
                if let Some(step) = step {
                    mark_compact_value(&mut used, local_count, step);
                }
            }
            ForDesc::ValidateEnumerate { source } => {
                mark_compact_value(&mut used, local_count, source);
            }
            ForDesc::IterNext { item, .. } => mark_compact_reg(&mut used, local_count, *item),
            ForDesc::RangeNext { item, next_state, .. } => {
                mark_compact_reg(&mut used, local_count, *item);
                mark_compact_reg(&mut used, local_count, *next_state);
            }
            ForDesc::PrepareIter => {}
        }
    }
    for state in &function.try_states {
        mark_compact_reg(&mut used, local_count, state.catch_register);
    }
    for meta in &function.awaits {
        mark_compact_reg(&mut used, local_count, meta.result_register);
        mark_compact_reg(&mut used, local_count, meta.task_register);
        for slot in &meta.spilled_slots {
            mark_compact_reg(&mut used, local_count, *slot);
        }
    }
    for range in &function.inline_ranges {
        if let Some(reg) = range.result_register {
            mark_compact_reg(&mut used, local_count, reg);
        }
    }

    let used_vec: Vec<Register> = used.into_iter().collect();
    let old_max = function.max_registers;
    let new_max = (local_count as u32 + used_vec.len() as u32).max(1) as Register;
    let mut map = vec![0u16; old_max as usize + 1];
    let mut used_before = 0usize;
    for old in 0..=old_max as u32 {
        let mapped = if old == 0 || old <= local_count as u32 {
            old as u16
        } else {
            while used_before < used_vec.len() && (used_vec[used_before] as u32) < old {
                used_before += 1;
            }
            local_count + used_before as u16
        };
        map[old as usize] = mapped;
    }
    let map_slot = |value: u32| -> Register {
        if value == 0 {
            0
        } else {
            map.get(value as usize).copied().unwrap_or(new_max)
        }
    };
    let map_opt = |value: Option<Register>| -> Option<Register> {
        value.map(|reg| map_slot(reg as u32))
    };

    for inst in &mut function.insts {
        if let LirOperand::Register(reg) = &mut inst.a {
            *reg = map_slot(*reg as u32);
        }
        if let LirOperand::Register(reg) = &mut inst.b {
            *reg = map_slot(*reg as u32);
        }
        if let LirOperand::Register(reg) = &mut inst.c {
            *reg = map_slot(*reg as u32);
        }
    }
    for desc in &mut function.list_descs {
        for value in &mut desc.items {
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.map_descs {
        for (key, value) in &mut desc.entries {
            remap_value(key, map_slot);
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.index_descs {
        remap_value(&mut desc.key, map_slot);
    }
    for desc in &mut function.slice_descs {
        for value in [&mut desc.start, &mut desc.stop, &mut desc.step]
            .into_iter()
            .flatten()
        {
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.format_descs {
        for part in &mut desc.parts {
            if let FormatPartDesc::Value(value) = part {
                remap_value(value, map_slot);
            }
        }
    }
    for desc in &mut function.calls {
        remap_value(&mut desc.callee, map_slot);
        for arg in &mut desc.args {
            remap_value(arg, map_slot);
        }
        for (_, value) in &mut desc.kwargs {
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.methods {
        match &mut desc.receiver {
            MethodReceiverDesc::Value(value) => remap_value(value, map_slot),
            MethodReceiverDesc::Place(place) => remap_place(place, map_slot),
        }
        for arg in &mut desc.args {
            remap_value(arg, map_slot);
        }
        for (_, value) in &mut desc.kwargs {
            remap_value(value, map_slot);
        }
    }
    for desc in &mut function.assigns {
        remap_place(&mut desc.place, map_slot);
        remap_value(&mut desc.value, map_slot);
    }
    for pattern in &mut function.patterns {
        remap_pattern(pattern, map_slot);
    }
    for desc in &mut function.constructs {
        match desc {
            ConstructDesc::CheckHead { head } => remap_value(head, map_slot),
            ConstructDesc::PrepareHead { head, variant_selected, .. } => {
                remap_value(head, map_slot);
                *variant_selected = map_slot(*variant_selected as u32);
            }
            ConstructDesc::Construct { head, fields } => {
                match head {
                    ConstructHeadDesc::Value(value) => remap_value(value, map_slot),
                    ConstructHeadDesc::Dotted { head, variant_selected, .. } => {
                        remap_value(head, map_slot);
                        remap_value(variant_selected, map_slot);
                    }
                }
                for (_, value) in fields {
                    remap_value(value, map_slot);
                }
            }
        }
    }
    for target in &mut function.binding_targets {
        if let LirBindingTarget::Register(reg) = target {
            *reg = map_slot(*reg as u32);
        }
    }
    for desc in &mut function.for_descs {
        match desc {
            ForDesc::PrepareRange { start, stop, step } => {
                remap_value(start, map_slot);
                remap_value(stop, map_slot);
                if let Some(step) = step {
                    remap_value(step, map_slot);
                }
            }
            ForDesc::ValidateEnumerate { source } => remap_value(source, map_slot),
            ForDesc::IterNext { item, clear, .. } => {
                *item = map_slot(*item as u32);
                if let Some(clear) = clear {
                    remap_watermark(clear, map_slot);
                }
            }
            ForDesc::RangeNext { item, next_state, clear, .. } => {
                *item = map_slot(*item as u32);
                *next_state = map_slot(*next_state as u32);
                if let Some(clear) = clear {
                    remap_watermark(clear, map_slot);
                }
            }
            ForDesc::PrepareIter => {}
        }
    }
    for handler in &mut function.exception_table {
        handler.waterline = map_slot(handler.waterline as u32);
    }
    for state in &mut function.try_states {
        state.catch_register = map_slot(state.catch_register as u32);
        state.waterline = map_slot(state.waterline as u32);
    }
    for meta in &mut function.awaits {
        meta.result_register = map_slot(meta.result_register as u32);
        meta.task_register = map_slot(meta.task_register as u32);
        for slot in &mut meta.spilled_slots {
            *slot = map_slot(*slot as u32);
        }
    }
    for range in &mut function.inline_ranges {
        remap_watermark(&mut range.clear, map_slot);
        range.result_register = map_opt(range.result_register);
    }
    for cleanup in &mut function.cleanups {
        cleanup.base = map_slot(cleanup.base) as u32;
        cleanup.end = map_slot(cleanup.end) as u32;
    }
    for reg in function.value_registers.values_mut() {
        let mapped = map_slot(*reg as u32);
        *reg = if mapped >= new_max {
            new_max.saturating_sub(1)
        } else {
            mapped
        };
    }
    function.max_registers = new_max;
}

fn remap_value(value: &mut LirValue, map_slot: impl Fn(u32) -> Register + Copy) {
    if let LirValue::Reg(reg) = value {
        *reg = map_slot(*reg as u32);
    }
}

fn remap_place(place: &mut PlaceDesc, map_slot: impl Fn(u32) -> Register + Copy) {
    for segment in &mut place.segments {
        if let PlaceSegmentDesc::Index(value) = segment {
            remap_value(value, map_slot);
        }
    }
}

fn remap_pattern(pattern: &mut PatternDesc, map_slot: impl Fn(u32) -> Register + Copy) {
    match pattern {
        PatternDesc::Bind(LirBindingTarget::Register(reg)) => {
            *reg = map_slot(*reg as u32);
        }
        PatternDesc::List(items) => {
            for item in items {
                remap_pattern(item, map_slot);
            }
        }
        PatternDesc::Variant { resolved_head, fields, .. } => {
            if let Some(value) = resolved_head {
                remap_value(value, map_slot);
            }
            for (_, field) in fields {
                remap_pattern(field, map_slot);
            }
        }
        PatternDesc::Wildcard | PatternDesc::Bind(_) | PatternDesc::Literal(_) => {}
    }
}

fn remap_watermark(watermark: &mut Watermark, map_slot: impl Fn(u32) -> Register + Copy) {
    watermark.base = map_slot(watermark.base) as u32;
    watermark.end = map_slot(watermark.end) as u32;
}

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
