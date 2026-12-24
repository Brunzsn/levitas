//! Decoded instruction metadata objects shared by the compiler and VM.

use levitas_core::ops::BinaryOp;
use levitas_core::ops::{MethodFlags, MethodId};
use levitas_core::value::Value;
use levitas_stdlib::BuiltinId;

#[derive(Debug, Clone)]
pub struct ParamMeta {
    pub name: String,
    pub slot: u16,
    pub has_default: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum CaptureSource {
    ParentLocal(u16),
    ParentCapture(u16),
}

#[derive(Debug, Clone)]
pub enum RootRef {
    Local(u16),
    Capture(u16),
    /// Dense immutable import binding root (slot resolved at compile time;
    /// name kept for exact diagnostics/fallback if the module was reset).
    Import { slot: Option<u16>, name: String },
    Name(String),
}

/// Sentinel stored in a compact `OP_LOAD_IMPORT` slot operand when the
/// compile context had no dense slot map (disassembly/standalone compile);
/// runtime resolves by the name operand instead.
pub const IMPORT_SLOT_NONE: u16 = u16::MAX;

#[derive(Debug, Clone)]
pub enum SegmentDesc {
    Index(u16),
    /// Index operand lowered to a direct value source: avoids
    /// a temp register + LOAD/clear around simple local/const/capture
    /// index expressions.
    IndexArg(ArgSource),
    /// Inline computed index operand (`lhs op const`) resolved when the
    /// segment is consumed, avoiding a temp register while preserving
    /// source order. `line` is the binary expression line.
    IndexComputed { op: BinaryOp, lhs: ArgSource, k: u32, line: u32 },
    Key(String),
}

#[derive(Debug, Clone)]
pub struct PlaceDesc {
    pub root: RootRef,
    pub segments: Vec<SegmentDesc>,
}

#[derive(Debug, Clone)]
pub enum BindingTarget {
    Local(u16),
    Global(u16),
    Imported(String),
}

#[derive(Debug, Clone)]
pub enum PatternDesc {
    Wildcard,
    Binding { target: BindingTarget },
    Literal(Value),
    Invalid,
    /// Destructuring pattern list (assignment / loop-pattern binding).
    List(Vec<PatternDesc>),
    /// Enum variant pattern. `meta_idx`/`check_idx` identify the
    /// `VariantHeadMeta` check resolved by `OP_RESOLVE_VARIANT_HEAD`;
    /// `variant`/`fields` stay for diagnostics and the name fallback
    /// used by Custom/host-built values and error paths.
    Variant {
        head_reg: u16,
        variant: String,
        fields: Vec<(String, PatternDesc)>,
        meta_idx: u32,
        check_idx: u32,
    },
}

#[derive(Debug, Clone)]
pub struct VariantCheck {
    pub variant: String,
    pub fields: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct VariantHeadMeta {
    pub checks: Vec<VariantCheck>,
}


#[derive(Debug, Clone, Copy)]
pub enum GlobalRhs {
    Const(u32),
    /// Already-evaluated temporary register (compound-assignment rhs
    /// evaluated before this instruction); read errors use the
    /// instruction line, matching the temp read.
    Reg(u16),
    /// Deferred direct local-slot read (plain self-assignment with a
    /// local rhs, fused); line is the binary expression line,
    /// matching the operand source line.
    DirectReg { reg: u16, line: u32 },
    /// Deferred module-global read; line is the rhs variable line.
    Global { slot: u16, line: u32 },
    /// Deferred imported-binding read; line is the rhs variable line.
    ImportSlot { slot: Option<u16>, name: u32, line: u32 },
    /// Deferred capture read; line is the rhs variable line.
    Capture { idx: u16, line: u32 },
}

#[derive(Debug, Clone)]
pub struct CompoundGlobalMeta {
    pub slot: u16,
    pub op: BinaryOp,
    pub rhs: GlobalRhs,
    /// Line for the undefined prior-value error: lhs variable line for
    /// a plain self-assignment, statement line for a compound
    /// assignment.
    pub lhs_line: u32,
    /// Evaluation order encoded at compile time: true for compound
    /// assignments (rhs evaluated first), false for plain
    /// self-assignments (lhs read first).
    pub rhs_first: bool,
}

#[derive(Debug, Clone)]
pub struct PatternBranchMeta {
    pub target_ip: u32,
    pub read_line: u32,
}


#[derive(Debug, Clone)]
pub struct AttrStep {
    pub name: String,
    pub line: u32,
    /// Dense export slot when this step's receiver is a statically known
    /// namespace import and the name is a frozen export of its dependency.
    pub export_slot: Option<u16>,
}

/// Static module-export attribute read: `value = module_export_name`.
/// The operands are the destination, receiver register, and this metadata
/// index; `name` indexes `Proto::names` for diagnostics/fallback.
#[derive(Debug, Clone, Copy)]
pub struct AttrExportMeta {
    pub name: u32,
    pub slot: u16,
}

#[derive(Debug, Clone)]
pub struct AttrPathMeta {
    pub steps: Vec<AttrStep>,
}

#[derive(Debug, Clone)]
pub struct CmpBranchMeta {
    pub op: BinaryOp,
    pub lhs: ValueSource,
    pub rhs: ValueSource,
    /// True: branch when the comparison is truthy (jump-if-true).
    /// False: branch when it is falsy (jump-if-false).
    pub jump_if_true: bool,
    pub target_ip: u32,
}

/// One pure comparison term in a fused short-circuit chain.
#[derive(Debug, Clone, Copy)]
pub struct CmpTerm {
    pub op: BinaryOp,
    pub lhs: ValueSource,
    pub rhs: ValueSource,
    pub line: u32,
}

/// Fused short-circuit chain of pure comparisons. `all == false` is an
/// OR-chain (true when any term is truthy); `all == true` is an
/// AND-chain (true when every term is truthy). Terms evaluate left to
/// right with the original per-term lines and stop as soon as the
/// combined result is decided.
#[derive(Debug, Clone)]
pub struct CmpChainMeta {
    pub terms: Vec<CmpTerm>,
    pub all: bool,
    pub jump_if_true: bool,
    pub target_ip: u32,
}

/// Branch on the truthiness of a pure metadata value source without
/// materializing it into a temporary register.
#[derive(Debug, Clone, Copy)]
pub struct ValueBranchMeta {
    pub value: ValueSource,
    pub jump_if_true: bool,
    pub target_ip: u32,
}

/// Fused two-update + comparison-chain branch. Executes `binary_srcs[first_src]`
/// into `first_dest`, then `binary_srcs[second_src]` into `second_dest`, then
/// branches on `cmp_chains[chain]`. Supports any two pure BINARY_SRC updates
/// immediately preceding a comparison-chain branch, preserving each original
/// instruction's line for diagnostics.
#[derive(Debug, Clone, Copy)]
pub struct PairBranchMeta {
    pub first_dest: u16,
    pub second_dest: u16,
    pub first_src: u32,
    pub second_src: u32,
    pub first_line: u32,
    pub second_line: u32,
    pub chain: u32,
}

/// One argument value source: an already-evaluated register/temporary,
/// a constant-pool entry, or a deferred direct read of a
/// local/capture/global/import with its original evaluation line.
/// Deferring a simple read cannot reorder side effects or error
/// precedence when the consumer resolves sources left to right, and
/// constants have no runtime work at all.
#[derive(Debug, Clone, Copy)]
pub enum ArgSource {
    Reg(u16),
    Const(u32),
    Local { slot: u16, line: u32 },
    Capture { idx: u16, line: u32 },
    Global { slot: u16, line: u32 },
    ImportSlot { slot: Option<u16>, name: u32, line: u32 },
}

#[derive(Debug, Clone)]
pub enum StaticCallee {
    /// Compile-time builtin identity: static calls dispatch by id and never
    /// match the builtin name string at runtime.
    Builtin(BuiltinId),
    ImportSlot { slot: Option<u16>, name: String },
    /// Parameter/self local that is guaranteed bound for the whole body;
    /// line/error metadata still comes from CallMeta.callee_line.
    Local(u16),
    /// Module-global slot read at call time; only emitted when all
    /// arguments are deferred pure reads/constants so global fetch errors
    /// keep their before-arguments ordering.
    Global(u16),
}

#[derive(Debug, Clone)]
pub struct CallMeta {
    /// Present for OP_CALL_STATIC: the callee is resolved without loading
    /// it into a register first. Dynamic OP_CALL leaves this None.
    pub callee: Option<StaticCallee>,
    pub callee_line: u32,
    pub args: Vec<ArgSource>,
    /// True when any argument source is a deferred local/capture read that
    /// must be validated before callee arity checks (preserving argument
    /// evaluation error precedence).
    pub has_deferred_args: bool,
    /// Number of leading positional arguments (call-site invariant,
    /// precomputed at compile time so VM calls avoid rescanning).
    pub positional_count: u16,
    pub keywords: Vec<(u16, String)>,
}

#[derive(Debug, Clone)]
pub enum MethodReceiver {
    Value(u16),
    Place(PlaceDesc),
}

#[derive(Debug, Clone)]
pub struct MethodMeta {
    /// The method name exactly as written. Preserved verbatim for
    /// diagnostics (`<name> has no method '<name>'`, alias arity
    /// messages such as `push() expects ...`) and for dispatching
    /// names with no interned id (module exports, host methods).
    pub method: String,
    /// Interned method identity resolved once at compile time:
    /// hot dispatch matches this tag, never the name string.
    pub id: MethodId,
    /// Receiver-independent dispatch flags derived from `id` at
    /// compile time (copy/sort/mutating-name/read-only/channel).
    pub flags: MethodFlags,
    pub args: Vec<ArgSource>,
    pub keywords: Vec<(u16, String)>,
    pub receiver: MethodReceiver,
    /// Dense export slot when the receiver is a statically known namespace
    /// import and this method names a frozen export of its dependency.
    pub module_export_slot: Option<u16>,
}

#[derive(Debug, Clone, Copy)]
pub enum ValueSource {
    Reg(u16),
    Const(u32),
    Capture { idx: u16, line: u32 },
    Global { slot: u16, line: u32 },
    ImportSlot { slot: Option<u16>, name: u32, line: u32 },
    /// Pure indexed read backed by `Proto::index_paths`.
    Index(u32),
    /// Unshadowed builtin `length(arg)` call; carries its argument
    /// source and call line so errors match the ordinary call path.
    Length { arg: ArgSource, call_line: u32 },
    /// Inline computed operand `reg op const` (e.g. the left side of
    /// `i % 2 == 0` in a fused comparison branch).
    BinaryConst { op: BinaryOp, reg: u16, k: u32, line: u32 },
}

/// One indexing step of an index path: the key source and the line of
/// the corresponding `base[key]` expression (used for key read errors
/// and out-of-range/index diagnostics).
#[derive(Debug, Clone, Copy)]
pub struct IndexStep {
    pub key: ValueSource,
    pub line: u32,
}

/// General chained index read `base[key_0][key_1]...`. Keeping the base
/// and keys as value sources lets the fast path walk nested containers
/// by reference without materializing intermediate rows.
#[derive(Debug, Clone)]
pub struct IndexPathMeta {
    pub base: ValueSource,
    pub steps: Vec<IndexStep>,
}

#[derive(Debug, Clone)]
pub struct BinarySrcMeta {
    pub op: BinaryOp,
    /// Precomputed OP_* opcode for the numeric fast path, so
    /// OP_BINARY_SRC does not rematch the BinaryOp enum on every run.
    pub opcode: u8,
    pub lhs: ValueSource,
    pub rhs: ValueSource,
    pub rhs_first: bool,
}

#[derive(Debug, Clone)]
pub struct IndexComputedMeta {
    pub op: BinaryOp,
    pub lhs: u16,
    pub k: u32,
    pub inner_line: u32,
    /// Signed displacement precomputed at compile time when the key is
    /// `lhs + k` or `lhs - k` with an integer constant `k` (the negated
    /// constant for Sub, so the runtime only does one checked_add).
    /// `None` keeps the generic apply_binary path for every other shape.
    pub offset: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct BindLocalsMeta {
    pub targets: Vec<(u16, ArgSource)>,
}

#[derive(Debug, Clone)]
pub struct AssignMeta {
    /// RHS operand source: simple constants/locals/captures are
    /// carried directly in metadata instead of a temp register.
    pub rhs: ArgSource,
    pub place: PlaceDesc,
    pub op: Option<BinaryOp>,
}

/// One collection/construction operand source lowered directly in
/// metadata instead of through a temporary LOAD_* instruction. Simple
/// bindings carry their source expression line so runtime read errors
/// keep the exact kind/message/line; complex expressions fall back to
/// a compiler temporary register (`Reg`).
#[derive(Debug, Clone, Copy)]
pub enum OperandSource {
    Reg(u16),
    Const(u32),
    Local { slot: u16, line: u32 },
    Capture { idx: u16, line: u32 },
    Global { slot: u16, line: u32 },
    ImportSlot { slot: Option<u16>, name: u32, line: u32 },
}

#[derive(Debug, Clone)]
pub struct ListSrcMeta {
    pub items: Vec<OperandSource>,
}

/// One source-lowered map literal entry. `validate_key` keeps the
/// dynamic-key validation step in source order: the runtime validates
/// each marked key before resolving its value (compile-time-valid
/// constant keys skip this exactly as they skip OP_VALIDATE_MAP_KEY).
#[derive(Debug, Clone, Copy)]
pub struct MapSrcEntry {
    pub key: OperandSource,
    pub key_line: u32,
    pub validate_key: bool,
    pub value: OperandSource,
}

#[derive(Debug, Clone)]
pub struct MapSrcMeta {
    pub entries: Vec<MapSrcEntry>,
}

#[derive(Debug, Clone)]
pub struct ConstructField {
    pub name: String,
    pub source: OperandSource,
}

#[derive(Debug, Clone)]
pub enum ConstructHead {
    /// Legacy register prefix form kept for hand-built protos.
    Prefix { reg: u16, last: String },
    /// Dotted head resolved and validated before field evaluation by
    /// OP_CONSTRUCT_PREPARE; the single head register holds either the
    /// enum type (variant string is `variant`) or the resolved record
    /// type, so no separate variant flag register is needed.
    Prepared { reg: u16, variant: String, prepare_idx: u32 },
    /// Legacy/hand-built direct register form; compiler fallback for a
    /// non-dotted head whose fields include complex expressions.
    Value(u16),
    /// Pure non-dotted head resolved directly from an operand source.
    Source(OperandSource),
    /// Pure dotted head resolved from a root operand source through
    /// intermediate attribute steps, then either an enum variant or a
    /// record attribute. `prepare_idx` indexes the compile-time
    /// supplied field names for enum plan caching.
    Dotted {
        root: OperandSource,
        steps: Vec<AttrStep>,
        last: String,
        prepare_idx: u32,
    },
}

#[derive(Debug, Clone)]
pub struct ConstructMeta {
    pub head: ConstructHead,
    pub fields: Vec<ConstructField>,
}

#[derive(Debug, Clone, Copy)]
pub enum SliceBoundMeta {
    /// Bound value held in a register at execution (borrowed,
    /// never cloned, by OP_SLICE).
    Reg(u16),
    /// Bound value from the proto constant pool: literal /
    /// constant-folded bounds skip the temp-register load entirely
    /// and are borrowed from `proto.constants` at execution.
    Const(u32),
}

#[derive(Debug, Clone)]
pub struct SliceMeta {
    pub start: Option<SliceBoundMeta>,
    pub stop: Option<SliceBoundMeta>,
    pub step: Option<SliceBoundMeta>,
}

#[derive(Debug, Clone)]
pub enum FormatPartMeta {
    Text(String),
    Reg(u16),
}

#[derive(Debug, Clone)]
pub struct FormatMeta {
    pub parts: Vec<FormatPartMeta>,
    /// Output capacity hint precomputed once at compile time:
    /// literal text lengths plus a 16-byte estimate per register
    /// part (same fold as format execution), avoiding refolding on
    /// every execution. Capacity is only a sizing hint; longer spellings
    /// grow the buffer amortized and output bytes are unaffected.
    pub capacity: usize,
}

impl FormatMeta {
    /// Build format metadata, computing the capacity hint from the
    /// parts once so execution never refolds them.
    pub fn new(parts: Vec<FormatPartMeta>) -> Self {
        let capacity = parts.iter().fold(0usize, |acc, part| {
            acc.saturating_add(match part {
                FormatPartMeta::Text(t) => t.len(),
                FormatPartMeta::Reg(_) => 16,
            })
        });
        FormatMeta { parts, capacity }
    }
}

#[derive(Debug, Clone)]
pub struct RaiseMeta {
    pub kind: String,
    pub message: String,
}

/// Statically resolved local/global destination for an enumerate-loop
/// binding written directly by OP_FOR_ENUMERATE_NEXT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopBindingTarget {
    Local(u16),
    Global(u16),
}

/// Item-binding mode for an enumerate loop, read by
/// OP_FOR_ENUMERATE_NEXT. `Pair` materializes a fresh `[index, value]`
/// pair list into the ordinary loop target; `Direct` writes the index
/// target directly and either the value target directly or the value
/// into the loop block's base+3 result register for a value subpattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnumerateBinding {
    Pair,
    Direct {
        index: LoopBindingTarget,
        value: Option<LoopBindingTarget>,
    },
}

#[derive(Debug, Clone)]
pub struct ForMeta {
    pub done_ip: u32,
    /// Optional direct loop-variable local slot written by FOR_NEXT /
    /// FOR_RANGE_NEXT instead of the generic base+3 result register.
    pub target_slot: Option<u16>,
    /// Optional direct loop-variable module-global slot written instead of
    /// base+3 (top-level loops with a module-global loop variable).
    pub target_global: Option<u16>,
    /// For the bottom-of-loop next op: jump back into the loop body after
    /// producing the next value. `None` is the loop-entry next.
    pub loop_ip: Option<u32>,
    /// Whether this bottom-of-loop next is the loop back-edge cancellation
    /// safepoint. The second (no-safepoint) bottom next is the target of
    /// continues that originate lexically inside a `finally` and override
    /// pending cancellation.
    pub backedge_safepoint: bool,
    /// Optional fused statement-end temp clear (register base). Runs before
    /// the back-edge cancellation check, matching CLEAR_TEMPS + LOOP_JUMP.
    pub clear_base: Option<u16>,
    /// Exclusive end of the fused clear range: one past the
    /// highest temp slot the loop body could have written. `0` means
    /// frame end and is only for hand-built metas; compiler
    /// emission always sets a precise end (or no clear at all when the
    /// body cannot write any temp).
    pub clear_end: u16,
    /// Present for OP_FOR_ENUMERATE_NEXT: direct index/value binding or
    /// fresh-pair fallback. `None` for range and ordinary iterators.
    pub enumerate: Option<EnumerateBinding>,
}

#[derive(Debug, Clone)]
pub struct FinallyOuter {
    pub try_id: u16,
    pub finally_ip: u32,
}

#[derive(Debug, Clone)]
pub struct FinallyMeta {
    pub try_id: u16,
    pub after_ip: u32,
    pub outer: Option<FinallyOuter>,
    pub outer_jump: Option<FinallyOuter>,
    pub break_target: Option<u32>,
    pub continue_target: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandlerAction {
    Catch,
    Finally(u16),
}

#[derive(Debug, Clone)]
pub struct ExceptionHandler {
    pub start: u32,
    pub end: u32,
    pub target: u32,
    pub action: HandlerAction,
    pub waterline: u16,
}

/// Runtime guard for an inlined global callee when module globals can be
/// rebound after compilation (entry module 0 + later REPL chunks). Continues
/// into the inline body only when the global slot still holds a VM function
/// with the expected proto id; otherwise jumps to fallback_ip, which executes
/// the ordinary call using the already-evaluated argument sources.
#[derive(Debug, Clone, Copy)]
pub struct InlineGuardMeta {
    pub global_slot: u16,
    pub expected_proto: u32,
    pub fallback_ip: u32,
}

/// Error/unwind cleanup span for one inlined callee activation. Active
/// (ip within start..end) ranges are dropped innermost-first before a
/// handler waterline clear or frame recycle, preserving callee-before-caller
/// host-value drop order despite sharing the caller frame.
#[derive(Debug, Clone, Copy)]
pub struct InlineRangeMeta {
    pub start: u32,
    pub end: u32,
    /// Callee-local/body-temp register range, cleared ascending.
    pub clear_base: u16,
    pub clear_end: u16,
    /// Result/scratch register cleared after the callee range on error.
    pub res_reg: u16,
}
