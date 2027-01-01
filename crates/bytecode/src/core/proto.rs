//! Immutable core proto objects and descriptor side tables.
//!
//! `CoreProto` is the bytecode-level counterpart of LIR `LFunction`: fixed
//! 32-bit code words, a direct per-word line table, and side tables for every
//! descriptor form emitted by committed lowering. All symbolic labels are
//! resolved to instruction-start word offsets; ranges are `[start, end)` word
//! ranges whose bounds are instruction starts (or `code.len()` for an end
//! bound). Source lines are `u32` values matching the per-word line table
//! (0 is the internal/synthetic marker).

use crate::{MethodFlags, MethodId, SharedConstant};
use levitas_core::ops::BinaryOp;
use levitas_core::value::Value;

use super::DecodeIter;

/// Send mirror of one `CoreProto` constant.
///
/// This deliberately reuses the existing `SharedConstant` representation:
/// compiled constants are literal values, recursively literal list/map
/// containers, builtin references, and record/enum type declarations. Each
/// isolate rebuilds local `Rc`-based `Value` constants from this mirror on
/// its own thread, preserving proto ids and per-constant type identity.
pub type CoreConstant = SharedConstant;

/// Frame capture source mirrored from HIR/SSA/LIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoreCaptureSource {
    /// Capture of a parent frame local slot.
    ParentLocal(u16),
    /// Capture of a parent closure capture index.
    ParentCapture(u16),
}

/// Parameter metadata carried by a core proto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreParamMeta {
    pub name: String,
    /// Frame-local slot holding the parameter.
    pub slot: u16,
    pub has_default: bool,
}

/// One source-derived cleanup point watermark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CoreCleanupPoint {
    pub line: u32,
    pub base: u32,
    /// Exclusive end watermark; `0` means frame end (`CLEAR_TEMPS` convention).
    pub end: u32,
}

/// Temp/cleanup watermark pair. `end == 0` follows the frame-end convention;
/// otherwise `base <= end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CoreWatermark {
    pub base: u32,
    pub end: u32,
}

impl CoreWatermark {
    pub const fn new(base: u32, end: u32) -> Self {
        Self { base, end }
    }
}

/// Exception-table handler action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoreHandlerAction {
    Catch,
    Finally,
}

/// One exception-table range in word offsets. `start..end` is half-open and
/// covers whole instructions; `target` is the handler instruction-start word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreExceptionHandler {
    pub start: u32,
    pub end: u32,
    pub target: u32,
    pub action: CoreHandlerAction,
    pub try_id: u16,
    pub waterline: u16,
}

/// Frame-side try-state metadata record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreTryState {
    pub id: u16,
    /// Synthetic handler trampoline word ip (starts with `BIND_CAUGHT`).
    pub handler: u32,
    /// Original SSA landing block entry word ip.
    pub landing: u32,
    /// Frame register receiving the caught error.
    pub catch_register: u16,
    /// Cleanup waterline used for this try state.
    pub waterline: u16,
}

/// Await spill/resume metadata for one `AWAIT` instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreAwaitMeta {
    /// Instruction-start word ip of the `AWAIT` instruction (its first word,
    /// including any `WIDE` prefix).
    pub await_ip: u32,
    /// Instruction-start word ip of the resume block.
    pub resume_ip: u32,
    /// Frame register receiving the awaited result (matches `AWAIT` A).
    pub result_register: u16,
    /// Frame register holding the awaited task operand (matches `AWAIT` B).
    pub task_register: u16,
    /// Optional handler trampoline word ip for the await error edge.
    pub error_handler: Option<u32>,
    /// Try-state id of `error_handler`.
    pub error_try_id: Option<u16>,
    /// Source line of the await terminator (matches the instruction line).
    pub line: u32,
    /// Sorted, unique frame slots live across the suspension edge.
    pub spilled_slots: Vec<u16>,
}

/// Error/unwind cleanup span for an inlined body region in word offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreInlineCleanupRange {
    /// Inclusive instruction-start word ip where the inlined body starts.
    pub start: u32,
    /// Exclusive end word ip (an instruction start or `code.len()`).
    pub end: u32,
    /// Temp range cleared on the landing path.
    pub clear: CoreWatermark,
    /// Optional result/scratch register cleared after the range.
    pub result_register: Option<u16>,
    /// Originating cleanup id when known.
    pub cleanup: Option<u32>,
}

/// A register/constant operand stored inside a descriptor side-table record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoreValue {
    /// Fixed frame register slot.
    Register(u16),
    /// Constant-pool index into `CoreProto::constants`.
    Const(u32),
}

/// Environment slot reference stored inside a descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoreSlotRef {
    Local(u16),
    Capture(u16),
    Global(u32),
    Import { slot: u32, name: u32 },
    Name(u32),
}

/// Unified binding target used by patterns and `BIND_CAUGHT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoreBindingTarget {
    /// Local frame register slot (also used by landing-block caught params).
    Register(u16),
    /// Module-global slot.
    Global(u32),
    /// Imported binding; errors if immutable propagation is attempted.
    Import { slot: u32, name: u32 },
}

/// Scope-resolved pattern head root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CorePatternHeadRoot {
    Slot(CoreSlotRef),
    Const(u32),
    Undefined(u32),
}

/// Static type-test descriptor embedded in pattern descriptors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreTypeTestDesc {
    Any,
    Never,
    None,
    Bool,
    Int,
    Float,
    String,
    Bytes,
    Error,
    Function { is_async: bool },
    List(Box<CoreTypeTestDesc>),
    Map(Box<CoreTypeTestDesc>, Box<CoreTypeTestDesc>),
    Task(Box<CoreTypeTestDesc>),
    Channel(Box<CoreTypeTestDesc>),
    Cell(Box<CoreTypeTestDesc>),
    Iterator(Box<CoreTypeTestDesc>),
    Optional(Box<CoreTypeTestDesc>),
    Host(u32),
    Nominal {
        root: CorePatternHeadRoot,
        head: Vec<u32>,
    },
}

/// Pattern descriptor side-table entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorePattern {
    Wildcard,
    Bind(CoreBindingTarget),
    TypedBind {
        target: CoreBindingTarget,
        ty: CoreTypeTestDesc,
    },
    TypeTest(CoreTypeTestDesc),
    Literal(u32),
    List(Vec<CorePattern>),
    Variant {
        root: CorePatternHeadRoot,
        head: Vec<u32>,
        variant: u32,
        fields: Vec<(u32, CorePattern)>,
        resolved_head: Option<CoreValue>,
    },
}

/// One lowered place segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CorePlaceSegment {
    Index(CoreValue),
    Attr(u32),
}

/// Lowered place descriptor (root plus ordered segments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorePlace {
    pub root: CoreSlotRef,
    pub segments: Vec<CorePlaceSegment>,
}

/// Call descriptor side-table record (`CALL`).
#[derive(Clone, PartialEq, Eq)]
pub struct CoreCallDesc {
    pub callee: CoreValue,
    pub args: Vec<CoreValue>,
    pub kwargs: Vec<(u32, CoreValue)>,
    /// Drop the call result immediately after return.
    pub discard: bool,
}

impl std::fmt::Debug for CoreCallDesc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "CoreCallDesc {{ callee: {:?}, args: {:?}, kwargs: {:?}",
            self.callee, self.args, self.kwargs
        )?;
        if self.discard {
            write!(f, ", discard: true")?;
        }
        write!(f, " }}")
    }
}

/// Method receiver descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreMethodReceiver {
    Value(CoreValue),
    Place(CorePlace),
}

/// Method call descriptor side-table record (`METHOD_CALL`).
#[derive(Clone, PartialEq, Eq)]
pub struct CoreMethodDesc {
    pub method: u32,
    pub method_id: MethodId,
    pub method_flags: MethodFlags,
    pub receiver: CoreMethodReceiver,
    pub args: Vec<CoreValue>,
    pub kwargs: Vec<(u32, CoreValue)>,
    pub export: Option<u32>,
    /// Drop the method result immediately after return.
    pub discard: bool,
}

impl std::fmt::Debug for CoreMethodDesc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "CoreMethodDesc {{ method: {:?}, method_id: {:?}, method_flags: {:?}, receiver: {:?}, args: {:?}, kwargs: {:?}, export: {:?}",
            self.method,
            self.method_id,
            self.method_flags,
            self.receiver,
            self.args,
            self.kwargs,
            self.export
        )?;
        if self.discard {
            write!(f, ", discard: true")?;
        }
        write!(f, " }}")
    }
}

/// Assignment/place descriptor (`ASSIGN_PLACE`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreAssignDesc {
    pub place: CorePlace,
    pub value: CoreValue,
    pub op: Option<BinaryOp>,
}

/// Attribute read descriptor (`GET_ATTR`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CoreAttrDesc {
    pub name: u32,
    pub export: Option<u32>,
    /// Clear the temporary base register after a successful read.
    pub consume_base: bool,
}

impl std::fmt::Debug for CoreAttrDesc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "CoreAttrDesc {{ name: {:?}, export: {:?}",
            self.name, self.export
        )?;
        if self.consume_base {
            write!(f, ", consume_base: true")?;
        }
        write!(f, " }}")
    }
}

/// Index read descriptor (`GET_INDEX`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CoreIndexDesc {
    pub key: CoreValue,
    /// Clear the temporary base register after a successful read.
    pub consume_base: bool,
}

impl std::fmt::Debug for CoreIndexDesc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CoreIndexDesc {{ key: {:?}", self.key)?;
        if self.consume_base {
            write!(f, ", consume_base: true")?;
        }
        write!(f, " }}")
    }
}

/// Slice descriptor (`SLICE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CoreSliceDesc {
    pub start: Option<CoreValue>,
    pub stop: Option<CoreValue>,
    pub step: Option<CoreValue>,
}

/// One formatted-string part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreFormatPart {
    Text(String),
    Value(CoreValue),
}

/// Format descriptor (`FORMAT`).
#[derive(Clone, PartialEq, Eq)]
pub struct CoreFormatDesc {
    pub parts: Vec<CoreFormatPart>,
    /// Executor consumes flagged temporary register operands instead of
    /// cloning them.
    pub consume: Vec<bool>,
}

impl std::fmt::Debug for CoreFormatDesc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CoreFormatDesc {{ parts: {:?}", self.parts)?;
        if let Some(last) = self.consume.iter().rposition(|&flag| flag) {
            write!(f, ", consume: {:?}", &self.consume[..=last])?;
        }
        write!(f, " }}")
    }
}

/// List construction descriptor (`MAKE_LIST`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreListDesc {
    pub items: Vec<CoreValue>,
}

/// Map construction descriptor (`MAKE_MAP`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreMapDesc {
    pub entries: Vec<(CoreValue, CoreValue)>,
}

/// Construction head descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreConstructHead {
    Value(CoreValue),
    Dotted {
        head: CoreValue,
        variant_selected: CoreValue,
        variant: u32,
    },
}

/// Construction descriptor side-table record (`CONSTRUCT`).
///
/// `CheckHead` and `PrepareHead` preserve the SSA `CheckConstructHead` and
/// `PrepareConstructHead` ordering/diagnostics without separate opcodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreConstructDesc {
    /// Validate the head value; the encoded instruction has no destination
    /// register (A is the canonical zero placeholder).
    CheckHead { head: CoreValue },
    /// Resolve dotted heads and write the resolved head into the instruction's
    /// A register plus the boolean `variant_selected` register.
    PrepareHead {
        head: CoreValue,
        name: u32,
        variant_selected: u16,
    },
    /// Ordinary record/enum construction.
    Construct {
        head: CoreConstructHead,
        fields: Vec<(u32, CoreValue)>,
    },
}

/// Variant-head resolution descriptor (`RESOLVE_VARIANT_HEAD`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreVariantHeadDesc {
    pub variant: u32,
    pub fields: Vec<u32>,
}

/// Raise descriptor (`RAISE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreRaiseDesc {
    pub kind: u32,
    pub message: u32,
}

/// Loop descriptor side-table record used by `FOR_PREPARE`/`FOR_NEXT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreForDesc {
    /// Generic `IterPrepare`: iterable already copied/moved into base register.
    PrepareIter,
    /// Range initialization from evaluated start/stop/optional step values.
    PrepareRange {
        start: CoreValue,
        stop: CoreValue,
        step: Option<CoreValue>,
    },
    /// `ValidateEnumerate`: validate the enumerate source without allocating.
    ValidateEnumerate { source: CoreValue },
    /// Generic iterator step: write next `item` or branch to `done` word ip.
    IterNext {
        item: u16,
        done: u32,
        backedge_safepoint: bool,
        clear: Option<CoreWatermark>,
    },
    /// Range step: write next `item`, or branch to `done` word ip. The
    /// `next_state` field is retained SSA state-carrier metadata; runtime
    /// range state lives in the frame loop-state slot.
    RangeNext {
        item: u16,
        next_state: u16,
        done: u32,
        backedge_safepoint: bool,
        clear: Option<CoreWatermark>,
    },
}

/// Outer finally reference inside a `CoreFinallyDesc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreFinallyOuter {
    pub try_id: u16,
    pub finally: u32,
}

/// Finally-dispatch descriptor (`DISPATCH_FINALLY`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreFinallyDesc {
    pub try_id: u16,
    pub after: u32,
    pub outer: Option<CoreFinallyOuter>,
    pub outer_jump: Option<CoreFinallyOuter>,
    pub break_target: Option<u32>,
    pub continue_target: Option<u32>,
}

/// An immutable encoded core function/module body.
///
/// The code representation is fixed-width 32-bit words with a direct per-word
/// line table and descriptor side tables; see the module docs for the exact
/// encoding and descriptor-mode contract. All label-like fields use encoded
/// word offsets, never LIR symbolic label ids.
#[derive(Debug, Clone, Default)]
pub struct CoreProto {
    pub name: String,
    pub is_function: bool,
    pub is_async: bool,
    /// Source-derived runtime type-test descriptor for this function's
    /// explicit result annotation (used by dynamic `task<T>` type tests).
    pub return_type_test: Option<CoreTypeTestDesc>,
    pub flow_line_zero: bool,
    pub repl_result: bool,
    /// Entry instruction-start word ip (always 0 for encoded functions).
    pub entry: u32,
    /// Fixed-width encoded instruction words.
    pub code: Vec<u32>,
    /// Direct per-word source line table; same length as `code`.
    pub lines: Vec<u32>,
    /// Per-instruction-start operand consume mask (bit 0 = B, bit 1 = C).
    /// Empty or zero for instructions that do not consume operands.
    pub consume_masks: Vec<u8>,
    pub constants: Vec<Value>,
    pub names: Vec<String>,
    pub local_names: Vec<String>,
    pub local_count: u16,
    pub temp_base: u16,
    pub max_registers: u16,
    pub copy_scratch_local: Option<u16>,
    pub self_slot: Option<u16>,
    pub params: Vec<CoreParamMeta>,
    pub capture_names: Vec<String>,
    pub capture_sources: Vec<CoreCaptureSource>,
    pub cleanups: Vec<CoreCleanupPoint>,
    /// Exception handler ranges in word offsets.
    pub exception_table: Vec<CoreExceptionHandler>,
    pub try_states: Vec<CoreTryState>,
    pub awaits: Vec<CoreAwaitMeta>,
    pub inline_ranges: Vec<CoreInlineCleanupRange>,
    // ---- descriptor side tables -----------------------------------------
    pub list_descs: Vec<CoreListDesc>,
    pub map_descs: Vec<CoreMapDesc>,
    pub attr_descs: Vec<CoreAttrDesc>,
    pub index_descs: Vec<CoreIndexDesc>,
    pub slice_descs: Vec<CoreSliceDesc>,
    pub format_descs: Vec<CoreFormatDesc>,
    pub calls: Vec<CoreCallDesc>,
    pub methods: Vec<CoreMethodDesc>,
    pub assigns: Vec<CoreAssignDesc>,
    pub patterns: Vec<CorePattern>,
    pub constructs: Vec<CoreConstructDesc>,
    pub variant_heads: Vec<CoreVariantHeadDesc>,
    pub raises: Vec<CoreRaiseDesc>,
    pub binding_targets: Vec<CoreBindingTarget>,
    pub for_descs: Vec<CoreForDesc>,
    pub finally_descs: Vec<CoreFinallyDesc>,
}

impl CoreProto {
    /// Source line for encoded word `ip` from the direct word table.
    #[inline]
    pub fn line_for(&self, ip: usize) -> u32 {
        self.lines.get(ip).copied().unwrap_or(0)
    }

    /// Operand consume mask for the instruction starting at word `ip`.
    #[inline]
    pub fn consume_mask_at(&self, ip: usize) -> u8 {
        self.consume_masks.get(ip).copied().unwrap_or(0)
    }

    /// Iterate decoded instructions over this proto's code words.
    pub fn decode(&self) -> DecodeIter<'_> {
        DecodeIter::new(&self.code)
    }

    /// Convert to the plain-data `Send` mirror for cross-isolate sharing.
    ///
    /// Mirrors the legacy `Proto::to_shared` contract: constants use
    /// `SharedConstant::from_value`, which supports compiled literal values
    /// and type declarations.
    pub fn to_shared(&self) -> SharedCoreProto {
        SharedCoreProto {
            name: self.name.clone(),
            is_function: self.is_function,
            is_async: self.is_async,
            return_type_test: self.return_type_test.clone(),
            flow_line_zero: self.flow_line_zero,
            repl_result: self.repl_result,
            entry: self.entry,
            code: self.code.clone(),
            lines: self.lines.clone(),
            consume_masks: self.consume_masks.clone(),
            constants: self.constants.iter().map(SharedConstant::from_value).collect(),
            names: self.names.clone(),
            local_names: self.local_names.clone(),
            local_count: self.local_count,
            temp_base: self.temp_base,
            max_registers: self.max_registers,
            copy_scratch_local: self.copy_scratch_local,
            self_slot: self.self_slot,
            params: self.params.clone(),
            capture_names: self.capture_names.clone(),
            capture_sources: self.capture_sources.clone(),
            cleanups: self.cleanups.clone(),
            exception_table: self.exception_table.clone(),
            try_states: self.try_states.clone(),
            awaits: self.awaits.clone(),
            inline_ranges: self.inline_ranges.clone(),
            list_descs: self.list_descs.clone(),
            map_descs: self.map_descs.clone(),
            attr_descs: self.attr_descs.clone(),
            index_descs: self.index_descs.clone(),
            slice_descs: self.slice_descs.clone(),
            format_descs: self.format_descs.clone(),
            calls: self.calls.clone(),
            methods: self.methods.clone(),
            assigns: self.assigns.clone(),
            patterns: self.patterns.clone(),
            constructs: self.constructs.clone(),
            variant_heads: self.variant_heads.clone(),
            raises: self.raises.clone(),
            binding_targets: self.binding_targets.clone(),
            for_descs: self.for_descs.clone(),
            finally_descs: self.finally_descs.clone(),
        }
    }

    /// Rebuild a local `CoreProto` from its `Send` mirror.
    pub fn from_shared(shared: SharedCoreProto) -> Self {
        shared.into_proto()
    }
}

/// Plain-data `Send` mirror of a `CoreProto` for sharing immutable code
/// across isolate threads. Constants are `CoreConstant` (`SharedConstant`);
/// every isolate materializes its own local `Rc` `Value` constants.
#[derive(Debug, Clone)]
pub struct SharedCoreProto {
    pub name: String,
    pub is_function: bool,
    pub is_async: bool,
    pub return_type_test: Option<CoreTypeTestDesc>,
    pub flow_line_zero: bool,
    pub repl_result: bool,
    pub entry: u32,
    pub code: Vec<u32>,
    pub lines: Vec<u32>,
    pub consume_masks: Vec<u8>,
    pub constants: Vec<CoreConstant>,
    pub names: Vec<String>,
    pub local_names: Vec<String>,
    pub local_count: u16,
    pub temp_base: u16,
    pub max_registers: u16,
    pub copy_scratch_local: Option<u16>,
    pub self_slot: Option<u16>,
    pub params: Vec<CoreParamMeta>,
    pub capture_names: Vec<String>,
    pub capture_sources: Vec<CoreCaptureSource>,
    pub cleanups: Vec<CoreCleanupPoint>,
    pub exception_table: Vec<CoreExceptionHandler>,
    pub try_states: Vec<CoreTryState>,
    pub awaits: Vec<CoreAwaitMeta>,
    pub inline_ranges: Vec<CoreInlineCleanupRange>,
    pub list_descs: Vec<CoreListDesc>,
    pub map_descs: Vec<CoreMapDesc>,
    pub attr_descs: Vec<CoreAttrDesc>,
    pub index_descs: Vec<CoreIndexDesc>,
    pub slice_descs: Vec<CoreSliceDesc>,
    pub format_descs: Vec<CoreFormatDesc>,
    pub calls: Vec<CoreCallDesc>,
    pub methods: Vec<CoreMethodDesc>,
    pub assigns: Vec<CoreAssignDesc>,
    pub patterns: Vec<CorePattern>,
    pub constructs: Vec<CoreConstructDesc>,
    pub variant_heads: Vec<CoreVariantHeadDesc>,
    pub raises: Vec<CoreRaiseDesc>,
    pub binding_targets: Vec<CoreBindingTarget>,
    pub for_descs: Vec<CoreForDesc>,
    pub finally_descs: Vec<CoreFinallyDesc>,
}

impl SharedCoreProto {
    /// Rebuild local `Rc`-based constants and produce a `CoreProto`.
    pub fn into_proto(self) -> CoreProto {
        CoreProto {
            name: self.name,
            is_function: self.is_function,
            is_async: self.is_async,
            return_type_test: self.return_type_test,
            flow_line_zero: self.flow_line_zero,
            repl_result: self.repl_result,
            entry: self.entry,
            code: self.code,
            lines: self.lines,
            consume_masks: self.consume_masks,
            constants: self.constants.iter().map(SharedConstant::to_value).collect(),
            names: self.names,
            local_names: self.local_names,
            local_count: self.local_count,
            temp_base: self.temp_base,
            max_registers: self.max_registers,
            copy_scratch_local: self.copy_scratch_local,
            self_slot: self.self_slot,
            params: self.params,
            capture_names: self.capture_names,
            capture_sources: self.capture_sources,
            cleanups: self.cleanups,
            exception_table: self.exception_table,
            try_states: self.try_states,
            awaits: self.awaits,
            inline_ranges: self.inline_ranges,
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
        }
    }

    /// Borrowing conversion when a copy of the mirror is needed.
    pub fn to_proto(&self) -> CoreProto {
        self.clone().into_proto()
    }
}
