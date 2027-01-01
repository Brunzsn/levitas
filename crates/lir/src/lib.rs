//! Lowered IR (LIR) for the 73-opcode core ISA (IR.md "Lowering to LIR
//! and bytecode").
//!
//! LIR is the last IR stage before bytecode encoding. It keeps the program
//! in a flat, label-addressed instruction stream whose instructions each name
//! one of the semantic operations from `core_isa::CoreOp` plus
//! typed operands and descriptor side-table indices. Lowering from verified
//! block-parameter SSA ([lower]) eliminates block parameters with parallel
//! copies, assigns deterministic frame slots, materializes constants for
//! register operands, lowers control flow/exceptions/await, and records the
//! metadata a later bytecode encoder and the runtime need.
//!
//! The LIR model deliberately has no bytecode encoder/runtime wiring yet.
//! Source lines are kept per instruction; synthetic instructions use
//! [`Line::INTERNAL`] or inherit the line of the operation they lower from.
//!
//! # Frame layout
//!
//! Registers `0..local_count` are lexical locals and parameters (`self` is
//! local `0` for named functions, inferred from committed function
//! metadata). Captures stay in the frame capture array and are read by
//! `LOAD_CAPTURE` with their `capture_sources`/`capture_names` preserved.
//! Every remaining defined SSA value gets one deterministic temporary slot
//! above `local_count`, `iteration` loops reserve 4-register blocks, and
//! lowering scratch/spill stages sit above the fixed layout. Source cleanup
//! watermarks are preserved verbatim in `CLEAN_TEMPS` and `cleanups`.
//!
//! # Descriptor-specialized forms
//!
//! * `Clone` of a temporary uses a reserved copy-scratch local
//!   (`STORE_LOCAL` copy + `LOAD_LOCAL` + `LOAD_NONE` clear) because the core
//!   ISA has no non-destructive register-to-register copy; `Clone` of a local
//!   is one `LOAD_LOCAL`.
//! * `CONSTRUCT` descriptor modes encode SSA `CheckConstructHead`
//!   (`ConstructDesc::CheckHead`) and `PrepareConstructHead`
//!   (`ConstructDesc::PrepareHead`), matching IR.md's disposition of legacy
//!   construct helpers into operand descriptors.
//! * `FOR_PREPARE`/`FOR_NEXT` carry [`ForDesc`] records for generic iterator
//!   preparation/stepping, SSA `RangePrepare`/`RangeNext`, and the
//!   non-allocating `ValidateEnumerate` validation mode.
//! * `finally` is already expanded into explicit CFG clones by the committed
//!   SSA builder; lowering preserves those clones and exception handlers
//!   while the try-state/finally-dispatch metadata tables remain part of the
//!   model for later passes and verification.

#![allow(dead_code)]

use levitas_ir::*;
use crate::core_isa::{CoreOp, Effects as CoreEffects};
use levitas_core::ops::{BinaryOp, MethodFlags, MethodId};
use std::collections::HashMap;

mod analysis;
pub mod core_isa;
pub mod dump;
mod error;
mod inst_lower;
pub mod legacy_isa;
pub mod lower;
mod opt;
mod plan;
pub mod verify;

#[cfg(test)]
mod tests;

pub use error::LowerError;
pub use lower::{lower_function, lower_functions};
pub use lower::lower_function_owned_verified;
pub use verify::{LirVerifyError, verify_function as verify_lir_function};

/// Symbolic label id in a lowered function (indexes `LFunction::labels`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LabelId(pub u32);

impl LabelId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Try-state id (indexes `LFunction::try_states`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LirTryId(pub u16);

impl LirTryId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Frame register index. Registers `0..local_count` are lexical locals and
/// parameters; temporaries live at `temp_base..max_registers`.
pub type Register = u16;

/// A value operand stored inside a descriptor side-table record. Register
/// operands refer to fixed frame slots; constants refer to `constants`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LirValue {
    Reg(Register),
    Const(ConstId),
}

impl LirValue {
    pub fn from_operand(operand: Operand, value_regs: &HashMap<ValueId, Register>) -> Self {
        match operand {
            Operand::Value(value) => LirValue::Reg(value_regs[&value]),
            Operand::Const(id) => LirValue::Const(id),
        }
    }
}

/// Reference to an environment slot inside a descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LirSlotRef {
    Local(LocalId),
    Capture(CaptureIdx),
    Global(GlobalSlot),
    Import { slot: ImportSlot, name: NameId },
    Name(NameId),
}

impl From<SlotRef> for LirSlotRef {
    fn from(slot: SlotRef) -> Self {
        match slot {
            SlotRef::Local(local) => LirSlotRef::Local(local),
            SlotRef::Capture(idx) => LirSlotRef::Capture(idx),
            SlotRef::Global(global) => LirSlotRef::Global(global),
            SlotRef::Import { slot, name } => LirSlotRef::Import { slot, name },
            SlotRef::Name(name) => LirSlotRef::Name(name),
        }
    }
}

/// Binding target used by patterns and unified `BIND_CAUGHT`.
///
/// `Register` covers lexical locals and the landing block parameter register
/// filled from the frame's caught-error state; the bytecode binding-target
/// descriptor distinguishes local/global/import targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LirBindingTarget {
    Register(Register),
    Global(GlobalSlot),
    Import { slot: ImportSlot, name: NameId },
}

impl LirBindingTarget {
    pub const fn from_value_target(target: ValueTarget) -> Self {
        match target {
            ValueTarget::Local(local) => LirBindingTarget::Register(local.0),
            ValueTarget::Global(global) => LirBindingTarget::Global(global),
            ValueTarget::Import { slot, name } => LirBindingTarget::Import { slot, name },
        }
    }
}

/// Pattern descriptor side-table entry with register/slot bindings resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternDesc {
    Wildcard,
    Bind(LirBindingTarget),
    TypedBind {
        target: LirBindingTarget,
        ty: TypeTestDesc,
    },
    TypeTest(TypeTestDesc),
    Literal(ConstId),
    List(Vec<PatternDesc>),
    Variant {
        root: PatternHeadRoot,
        head: Vec<NameId>,
        variant: NameId,
        fields: Vec<(NameId, PatternDesc)>,
        resolved_head: Option<LirValue>,
    },
}

/// One lowered place segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceSegmentDesc {
    Index(LirValue),
    Attr(NameId),
}

/// Lowered place descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceDesc {
    pub root: LirSlotRef,
    pub segments: Vec<PlaceSegmentDesc>,
}

impl PlaceDesc {
    pub fn from_place(place: &Place, value_regs: &HashMap<ValueId, Register>) -> Self {
        Self {
            root: place.root.into(),
            segments: place
                .segments
                .iter()
                .map(|segment| match segment {
                    PlaceSegment::Index(operand) => {
                        PlaceSegmentDesc::Index(LirValue::from_operand(*operand, value_regs))
                    }
                    PlaceSegment::Attr(name) => PlaceSegmentDesc::Attr(*name),
                })
                .collect(),
        }
    }
}

/// Call descriptor side-table record (`CALL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallDesc {
    pub callee: LirValue,
    pub args: Vec<LirValue>,
    pub kwargs: Vec<(NameId, LirValue)>,
    /// Drop the call result immediately after return instead of leaving it
    /// in the destination register for a following clear/drop.
    pub discard: bool,
}

/// Method receiver descriptor (`METHOD_CALL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MethodReceiverDesc {
    Value(LirValue),
    Place(PlaceDesc),
}

/// Method call descriptor side-table record (`METHOD_CALL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodDesc {
    pub method: NameId,
    pub method_id: MethodId,
    pub method_flags: MethodFlags,
    pub receiver: MethodReceiverDesc,
    pub args: Vec<LirValue>,
    pub kwargs: Vec<(NameId, LirValue)>,
    pub export: Option<ExportSlot>,
    /// Drop the method result immediately after return.
    pub discard: bool,
}

/// Assignment/place descriptor (`ASSIGN_PLACE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignDesc {
    pub place: PlaceDesc,
    pub value: LirValue,
    pub op: Option<BinaryOp>,
}

/// Attribute read descriptor (`GET_ATTR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttrDesc {
    pub name: NameId,
    pub export: Option<ExportSlot>,
    /// Clear the temporary base register after a successful read.
    pub consume_base: bool,
}

/// Index read descriptor (`GET_INDEX`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexDesc {
    pub key: LirValue,
    /// Clear the temporary base register after a successful read.
    pub consume_base: bool,
}

/// Slice descriptor (`SLICE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SliceDesc {
    pub start: Option<LirValue>,
    pub stop: Option<LirValue>,
    pub step: Option<LirValue>,
}

/// One formatted-string part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatPartDesc {
    Text(String),
    Value(LirValue),
}

/// Format descriptor (`FORMAT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatDesc {
    pub parts: Vec<FormatPartDesc>,
    /// Per-part flag: consume a temporary register operand instead of cloning
    /// it, transferring ownership to the format operation.
    pub consume: Vec<bool>,
}

/// List construction descriptor (`MAKE_LIST`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListDesc {
    pub items: Vec<LirValue>,
}

/// Map construction descriptor (`MAKE_MAP`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapDesc {
    pub entries: Vec<(LirValue, LirValue)>,
}

/// Construction head descriptor (`CONSTRUCT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstructHeadDesc {
    Value(LirValue),
    Dotted {
        head: LirValue,
        variant_selected: LirValue,
        variant: NameId,
    },
}

/// Construct descriptor side-table record (`CONSTRUCT`).
///
/// The SSA-level `CheckConstructHead` and `PrepareConstructHead` operations
/// have no separate core opcode (IR.md disposition: construct helpers lower
/// to operand descriptors on `CONSTRUCT`). They lower to the validation and
/// preparation descriptor modes below so their diagnostics and source order
/// stay between head evaluation and field evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstructDesc {
    /// SSA `CheckConstructHead`: validate the head value; no result register.
    CheckHead { head: LirValue },
    /// SSA `PrepareConstructHead`: resolve dotted heads and write the
    /// resolved head into the instruction's `a` register plus the boolean
    /// `variant_selected` into the register recorded here.
    PrepareHead {
        head: LirValue,
        name: NameId,
        variant_selected: Register,
    },
    /// Ordinary `Construct`.
    Construct {
        head: ConstructHeadDesc,
        fields: Vec<(NameId, LirValue)>,
    },
}

/// Variant-head resolution descriptor (`RESOLVE_VARIANT_HEAD`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantHeadDesc {
    pub variant: NameId,
    pub fields: Vec<NameId>,
}

/// Raise descriptor (`RAISE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaiseDesc {
    pub kind: NameId,
    pub message: NameId,
}

/// Temp/cleanup watermark pair. `end == 0` follows the `CLEAR_TEMPS`
/// frame-end convention; otherwise `base <= end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Watermark {
    pub base: u32,
    pub end: u32,
}

impl Watermark {
    pub const fn new(base: u32, end: u32) -> Self {
        Self { base, end }
    }
}

/// Loop descriptor side-table record used by `FOR_PREPARE`/`FOR_NEXT`.
///
/// The committed SSA builder decomposes iteration into explicit
/// `IterPrepare`/`IterNext`, `RangePrepare`/`RangeNext`, and
/// `ValidateEnumerate`. Lowering maps those operations onto the two core
/// iteration opcodes with these symbolic loop descriptors, preserving exact
/// diagnostic lines and state ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForDesc {
    /// Generic `IterPrepare`: iterable has been copied/moved into the loop
    /// block's base register; `FOR_PREPARE` snapshots it into the block.
    PrepareIter,
    /// Symbolic `RangePrepare`: validate range arguments at the instruction
    /// line and initialize range loop state at the base register block.
    PrepareRange {
        start: LirValue,
        stop: LirValue,
        step: Option<LirValue>,
    },
    /// `ValidateEnumerate`: validate that the value is a list/string/bytes/map
    /// with enumerate's exact type diagnostic, without allocating.
    ValidateEnumerate { source: LirValue },
    /// Generic `IterNext`/`FOR_NEXT`: write the next item into `item` on
    /// success (fall through) or branch to `done` when exhausted.
    IterNext {
        item: Register,
        done: LabelId,
        backedge_safepoint: bool,
        clear: Option<Watermark>,
    },
    /// `RangeNext`/`FOR_NEXT`: write the next item into `item`, or branch
    /// to `done`. `next_state` is retained SSA state-carrier metadata; the
    /// runtime keeps range state in the frame loop-state slot instead of
    /// writing that register on every iteration.
    RangeNext {
        item: Register,
        next_state: Register,
        done: LabelId,
        backedge_safepoint: bool,
        clear: Option<Watermark>,
    },
}

impl ForDesc {
    pub const fn item_register(&self) -> Option<Register> {
        match self {
            ForDesc::IterNext { item, .. } | ForDesc::RangeNext { item, .. } => Some(*item),
            _ => None,
        }
    }
}

/// One label in the flat LIR instruction stream. `target` is an instruction
/// index in `LFunction::insts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LirLabel {
    pub id: LabelId,
    pub target: u32,
}

/// Instruction-range span of one SSA block in the flattened stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LirBlockSpan {
    pub block: BlockId,
    pub label: LabelId,
    pub start: u32,
    pub end: u32,
}

/// Symbolic LIR operand. Variants cover core-ISA register/slot operands and
/// typed descriptor side-table indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LirOperand {
    None,
    Register(Register),
    Local(LocalId),
    Global(GlobalSlot),
    Capture(CaptureIdx),
    ImportSlot(ImportSlot),
    Const(ConstId),
    Name(NameId),
    Proto(FunctionId),
    Param(u16),
    TryState(LirTryId),
    FlowKind(u8),
    Label(LabelId),
    ListDesc(u32),
    MapDesc(u32),
    AttrDesc(u32),
    IndexDesc(u32),
    SliceDesc(u32),
    FormatDesc(u32),
    CallDesc(u32),
    MethodDesc(u32),
    AssignDesc(u32),
    PatternDesc(u32),
    ConstructDesc(u32),
    VariantHeadDesc(u32),
    FinallyDesc(u32),
    ForDesc(u32),
    RaiseDesc(u32),
    BindingTargetDesc(u32),
}

/// One lowered instruction: a core opcode with its symbolic operands and
/// direct source line. `target` is present only on control-flow ops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LirInst {
    pub op: CoreOp,
    pub a: LirOperand,
    pub b: LirOperand,
    pub c: LirOperand,
    pub target: Option<LabelId>,
    pub line: Line,
    /// Bit 0: consume operand B after success; bit 1: consume operand C.
    pub consume: u8,
}

impl LirInst {
    pub const fn new(
        op: CoreOp,
        a: LirOperand,
        b: LirOperand,
        c: LirOperand,
        target: Option<LabelId>,
        line: Line,
    ) -> Self {
        Self {
            op,
            a,
            b,
            c,
            target,
            line,
            consume: 0,
        }
    }

    pub fn effects(&self) -> CoreEffects {
        self.op.effects()
    }
}

/// Exception-table handler action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LirHandlerAction {
    Catch,
    Finally,
}

/// One exception-table range. `start..end` are instruction indices in
/// `LFunction::insts`; `target` is the handler label; `waterline` is the
/// frame-register cleanup waterline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LirExceptionHandler {
    pub start: u32,
    pub end: u32,
    pub target: LabelId,
    pub action: LirHandlerAction,
    pub try_id: LirTryId,
    pub waterline: Register,
}

/// Try-state metadata record (frame-side try state).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TryStateMeta {
    pub id: LirTryId,
    /// Synthetic handler entry targeted by the exception table. It binds the
    /// frame's caught-error value into `catch_register` and jumps to
    /// `landing`.
    pub handler: LabelId,
    /// Original SSA landing block label.
    pub landing: LabelId,
    /// Frame register receiving the caught error (the landing block param).
    pub catch_register: Register,
    /// Cleanup waterline used for this try state.
    pub waterline: Register,
}

/// Finally-dispatch metadata record (side table for `DISPATCH_FINALLY`).
/// Symbolic labels replace legacy instruction indices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinallyDesc {
    pub try_id: LirTryId,
    pub after: LabelId,
    pub outer: Option<FinallyOuterDesc>,
    pub outer_jump: Option<FinallyOuterDesc>,
    pub break_target: Option<LabelId>,
    pub continue_target: Option<LabelId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinallyOuterDesc {
    pub try_id: LirTryId,
    pub finally: LabelId,
}

/// Await spill/resume metadata for one `Await` terminator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwaitMeta {
    /// Label placed at the `AWAIT` instruction itself.
    pub await_label: LabelId,
    /// Resume block label (control jumps there after the await instruction).
    pub resume: LabelId,
    /// Frame register receiving the awaited result (the resume block param).
    pub result_register: Register,
    /// Register holding the awaited task operand.
    pub task_register: Register,
    /// Trampoline handler label for the await error edge, when protected.
    pub error_handler: Option<LabelId>,
    /// Try-state id of `error_handler`.
    pub error_try_id: Option<LirTryId>,
    /// Source line of the await terminator.
    pub line: Line,
    /// Sorted, unique frame slots holding linear values live across the
    /// suspension edge. Every such value already has a stable frame slot in
    /// LIR; the metadata records the spill set required by the scheduler.
    pub spilled_slots: Vec<Register>,
}

/// Error/unwind cleanup span for an inlined body region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineCleanupRange {
    /// Inclusive instruction index where the inlined body starts.
    pub start: u32,
    /// Exclusive instruction index where the inlined body ends.
    pub end: u32,
    /// Temp range cleared on the landing path.
    pub clear: Watermark,
    /// Optional result/scratch register cleared after the range.
    pub result_register: Option<Register>,
    /// Originating cleanup id when known.
    pub cleanup: Option<CleanupId>,
}

/// One lowered function in the 73-op core ISA representation.
#[derive(Debug, Clone)]
pub struct LFunction {
    pub name: String,
    pub is_function: bool,
    pub is_async: bool,
    /// Runtime type-test descriptor for an explicit result annotation,
    /// retained only for `task<T>` result-type verification.
    pub return_type_test: Option<TypeTestDesc>,
    /// Root-flow options mirrored for later proto construction. The committed
    /// `CFunction` does not carry these yet, so lowering initializes them to
    /// `false`.
    pub flow_line_zero: bool,
    pub repl_result: bool,
    pub params: Vec<ParamDecl>,
    pub self_slot: Option<LocalId>,
    pub locals: Vec<LocalDecl>,
    pub capture_sources: Vec<CaptureSource>,
    pub capture_names: Vec<String>,
    /// Number of local slots (`locals.len()`), including the reserved copy
    /// scratch local when lowering needs one.
    pub local_count: Register,
    /// First temporary register (`== local_count`).
    pub temp_base: Register,
    /// One past the highest frame register index used by the function.
    pub max_registers: Register,
    /// Reserved copy-scratch local slot used to lower non-destructive
    /// `Clone`/`MOVE_REG` copies without consuming the source.
    pub copy_scratch_local: Option<LocalId>,
    pub constants: Vec<Constant>,
    pub names: Vec<String>,
    pub cleanups: Vec<CleanupPoint>,
    /// Provenance map from SSA values to their fixed frame registers.
    pub value_registers: HashMap<ValueId, Register>,
    pub insts: Vec<LirInst>,
    pub labels: Vec<LirLabel>,
    pub entry: LabelId,
    pub block_spans: Vec<LirBlockSpan>,
    /// Descriptor side tables.
    pub list_descs: Vec<ListDesc>,
    pub map_descs: Vec<MapDesc>,
    pub attr_descs: Vec<AttrDesc>,
    pub index_descs: Vec<IndexDesc>,
    pub slice_descs: Vec<SliceDesc>,
    pub format_descs: Vec<FormatDesc>,
    pub calls: Vec<CallDesc>,
    pub methods: Vec<MethodDesc>,
    pub assigns: Vec<AssignDesc>,
    pub patterns: Vec<PatternDesc>,
    pub constructs: Vec<ConstructDesc>,
    pub variant_heads: Vec<VariantHeadDesc>,
    pub raises: Vec<RaiseDesc>,
    pub binding_targets: Vec<LirBindingTarget>,
    pub for_descs: Vec<ForDesc>,
    /// Side table for `DISPATCH_FINALLY` descriptors. The committed SSA
    /// builder expands `finally` into explicit CFG clones, so lowering emits
    /// ordered error/success paths and exception-table handlers directly;
    /// this table is retained for later SSA passes and hand-built LIR and is
    /// structurally verified.
    pub finally_descs: Vec<FinallyDesc>,
    /// Control-flow metadata.
    pub exception_table: Vec<LirExceptionHandler>,
    pub try_states: Vec<TryStateMeta>,
    pub awaits: Vec<AwaitMeta>,
    pub inline_ranges: Vec<InlineCleanupRange>,
}

impl LFunction {
    pub fn instruction(&self, index: usize) -> Option<&LirInst> {
        self.insts.get(index)
    }

    pub fn label_target(&self, label: LabelId) -> Option<u32> {
        self.labels.get(label.index()).map(|entry| entry.target)
    }

    pub fn reg_for_value(&self, value: ValueId) -> Option<Register> {
        self.value_registers.get(&value).copied()
    }

    /// Direct line lookup for an instruction index, mirroring the proto line
    /// table contract.
    pub fn line_for(&self, index: usize) -> Option<Line> {
        self.insts.get(index).map(|inst| inst.line)
    }
}

/// Convenience alias so callers can refer to the core effect type from the
/// LIR module without importing `bytecode::core_isa` again.
pub type CoreOpEffects = CoreEffects;
