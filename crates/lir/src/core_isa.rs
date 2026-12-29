//! Core bytecode ISA schema and legacy opcode disposition (IR.md).
//!
//! This module is the single self-contained definition of the 73-opcode core
//! ISA described in `IR.md` ("Core bytecode ISA" and "Legacy opcode
//! disposition"):
//!
//! * [`CoreOp::Wide`] (opcode byte 0) is the encoding escape prefix.
//! * The remaining 72 opcodes (1..=72) are the semantic operations in the
//!   eight IR.md categories. Numeric opcode values follow the order in which
//!   IR.md lists the operations (`WIDE` then category order), and are stable.
//! * Each operation carries effect-classification flags, operand descriptors
//!   (compact word slots A/B/C plus the relaxed/control-flow `Extra` field),
//!   a result count and result ownership classification, and a short summary.
//! * [`LEGACY_OPS`] accounts for every one of the 121 former legacy opcode
//!   bytes (0..=120) as historical disposition data.
//!
//! # Disposition arithmetic
//!
//! IR.md states: the legacy ISA had 121 opcode bytes (`WIDE` plus 120 semantic
//! opcodes). The core ISA has 73 (`WIDE` plus 72 semantic opcodes): 71 legacy
//! semantic opcodes survive unchanged, the three legacy caught-binding variants
//! collapse into one unified `BIND_CAUGHT`, and 49 legacy semantic opcodes
//! disappear in total (net reduction 48 opcodes).
//!
//! To avoid double-counting while keeping the disposition enum mutually
//! exclusive, this module splits the 49 disappearing legacy semantic opcodes
//! into:
//!
//! * [`LegacyDisposition::ReplacedByCore`] (3): `BIND_CAUGHT_LOCAL`,
//!   `BIND_CAUGHT_GLOBAL`, `BIND_CAUGHT_IMPORTED` -> unified `BIND_CAUGHT`.
//! * [`LegacyDisposition::Removed`] (46): the remaining IR.md removal bullets.
//!
//! Totals:
//!
//! ```text
//! 121 legacy bytes = 1 WIDE + 120 semantic
//! 120 semantic     = 71 Kept + 3 ReplacedByCore + 46 Removed
//! 49 disappeared   = 3 ReplacedByCore + 46 Removed
//!  72 core semantic = 71 surviving legacy + 1 new BIND_CAUGHT
//! ```
//!
//! `WIDE` is kept as both legacy byte 0 and core byte 0. The former legacy
//! `OP_*` constants, proto format, compiler, runtime, and disassembler are
//! removed; this table is self-contained historical schema documentation.

use std::fmt;

// ---- top-level counts ------------------------------------------------------

/// Total number of core ISA opcode bytes (`WIDE` + 72 semantic operations).
pub const CORE_OPCODE_COUNT: usize = 73;

/// Number of core ISA semantic operation bytes (excluding `WIDE`).
pub const CORE_SEMANTIC_OPCODE_COUNT: usize = 72;

/// Number of core semantic operations that are new (not legacy survivors):
/// the unified `BIND_CAUGHT`.
pub const CORE_NEW_SEMANTIC_COUNT: usize = 1;

/// Total number of legacy opcode bytes in the former legacy ISA.
pub const LEGACY_OPCODE_COUNT: usize = 121;

/// Number of legacy semantic opcode bytes (excluding `WIDE`).
pub const LEGACY_SEMANTIC_OPCODE_COUNT: usize = 120;

/// Legacy bytes kept: `WIDE` plus 71 surviving semantic operations.
pub const LEGACY_KEPT_COUNT: usize = 72;

/// Legacy semantic operations kept unchanged in the core ISA.
pub const LEGACY_KEPT_SEMANTIC_COUNT: usize = 71;

/// Legacy caught-binding variants replaced by the unified `BIND_CAUGHT`.
pub const LEGACY_REPLACED_COUNT: usize = 3;

/// Legacy semantic operations removed with no replacement core opcode.
pub const LEGACY_REMOVED_COUNT: usize = 46;

/// IR.md's "49 legacy semantic opcodes disappear in total": the 3 caught-binding
/// variants replaced by `BIND_CAUGHT` plus the 46 removed semantic operations.
pub const LEGACY_DISAPPEARED_COUNT: usize =
    LEGACY_REPLACED_COUNT + LEGACY_REMOVED_COUNT;

/// Net opcode reduction from legacy (121) to core (73).
pub const OPCODE_NET_REDUCTION: usize = LEGACY_OPCODE_COUNT - CORE_OPCODE_COUNT;

// ---- categories ------------------------------------------------------------

/// The 72 semantic core operations are grouped into the eight IR.md categories;
/// the encoding-only `WIDE` prefix has its own [`OpCategory::Encoding`] group so
/// category counts sum to all 73 core opcode bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpCategory {
    Encoding,
    LoadsStoresFrame,
    ArithmeticComparisonTruthiness,
    ControlFlow,
    CallsClosuresAsyncReturns,
    CollectionsObjectsFormatting,
    ConstructionAssignmentPatterns,
    ExceptionsNonLocalFlow,
    Iteration,
}

impl OpCategory {
    /// All categories in schema order.
    pub const ALL: [OpCategory; 9] = [
        OpCategory::Encoding,
        OpCategory::LoadsStoresFrame,
        OpCategory::ArithmeticComparisonTruthiness,
        OpCategory::ControlFlow,
        OpCategory::CallsClosuresAsyncReturns,
        OpCategory::CollectionsObjectsFormatting,
        OpCategory::ConstructionAssignmentPatterns,
        OpCategory::ExceptionsNonLocalFlow,
        OpCategory::Iteration,
    ];

    /// Stable snake_case category name.
    pub const fn name(self) -> &'static str {
        match self {
            OpCategory::Encoding => "encoding",
            OpCategory::LoadsStoresFrame => "loads_stores_frame",
            OpCategory::ArithmeticComparisonTruthiness => {
                "arithmetic_comparison_truthiness"
            }
            OpCategory::ControlFlow => "control_flow",
            OpCategory::CallsClosuresAsyncReturns => "calls_closures_async_returns",
            OpCategory::CollectionsObjectsFormatting => "collections_objects_formatting",
            OpCategory::ConstructionAssignmentPatterns => {
                "construction_assignment_patterns"
            }
            OpCategory::ExceptionsNonLocalFlow => "exceptions_non_local_flow",
            OpCategory::Iteration => "iteration",
        }
    }

    /// IR.md section heading for the category.
    pub const fn description(self) -> &'static str {
        match self {
            OpCategory::Encoding => "Encoding prefix",
            OpCategory::LoadsStoresFrame => "Loads/stores/frame",
            OpCategory::ArithmeticComparisonTruthiness => {
                "Arithmetic/comparison/truthiness"
            }
            OpCategory::ControlFlow => "Control flow",
            OpCategory::CallsClosuresAsyncReturns => "Calls/closures/async/returns",
            OpCategory::CollectionsObjectsFormatting => {
                "Collections/objects/formatting"
            }
            OpCategory::ConstructionAssignmentPatterns => {
                "Construction/assignment/patterns"
            }
            OpCategory::ExceptionsNonLocalFlow => "Exceptions/non-local flow",
            OpCategory::Iteration => "Iteration",
        }
    }

    /// Number of core opcode bytes declared for this category by IR.md
    /// (including the 1 encoding opcode for [`OpCategory::Encoding`]).
    pub const fn declared_count(self) -> usize {
        match self {
            OpCategory::Encoding => 1,
            OpCategory::LoadsStoresFrame => 14,
            OpCategory::ArithmeticComparisonTruthiness => 22,
            OpCategory::ControlFlow => 4,
            OpCategory::CallsClosuresAsyncReturns => 6,
            OpCategory::CollectionsObjectsFormatting => 7,
            OpCategory::ConstructionAssignmentPatterns => 6,
            OpCategory::ExceptionsNonLocalFlow => 11,
            OpCategory::Iteration => 2,
        }
    }

    /// Number of semantic operations (excludes the `Encoding` category).
    pub const fn declared_semantic_count(self) -> usize {
        match self {
            OpCategory::Encoding => 0,
            _ => self.declared_count(),
        }
    }
}

// ---- effect flags ----------------------------------------------------------

/// Fixed effect set for a core operation (IR.md "Effect classification").
///
/// `Pure` is exclusive: a pure operation carries exactly [`Effects::PURE`] and
/// no other flag. Every semantic operation carries at least one flag.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Effects(u16);

impl Effects {
    /// No observable effect, cannot error, does not allocate, and does not
    /// touch environment state.
    pub const PURE: Self = Self(1 << 0);
    /// May raise a catchable Levitas error at its instruction line.
    pub const CAN_ERROR: Self = Self(1 << 1);
    /// Reads module globals, imports, captures, or mutable places/frame state.
    pub const READS_ENV: Self = Self(1 << 2);
    /// Writes module globals, places, mutable shared handles, or frame state.
    pub const WRITES_ENV: Self = Self(1 << 3);
    /// Invokes user/host code; acts as an ordering barrier and may re-enter
    /// the VM, mutate environments/handles, throw, safepoint, or (in general)
    /// suspend.
    pub const CALLS: Self = Self(1 << 4);
    /// May allocate a heap value visible to allocation-sensitive tests/limits.
    pub const ALLOCATES: Self = Self(1 << 5);
    /// Cancellation check and/or scoped shared-handle collector point.
    pub const SAFEPOINT: Self = Self(1 << 6);
    /// `await` suspension boundary; terminates a block in SSA.
    pub const SUSPENDS: Self = Self(1 << 7);

    /// Empty effect set (used only for bit operations; semantic ops always
    /// carry at least one flag).
    pub const NONE: Self = Self(0);

    /// Union of two effect sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Intersection of two effect sets.
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Whether every flag in `other` is present in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Whether no flags are set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether this is exactly the exclusive `Pure` classification.
    pub const fn is_pure(self) -> bool {
        self.0 == Self::PURE.0
    }

    /// Raw flag bits.
    pub const fn bits(self) -> u16 {
        self.0
    }
}

impl Default for Effects {
    fn default() -> Self {
        Self::NONE
    }
}

impl std::ops::BitOr for Effects {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl fmt::Debug for Effects {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return f.write_str("Effects(NONE)");
        }
        let flags: [(Effects, &str); 8] = [
            (Effects::PURE, "PURE"),
            (Effects::CAN_ERROR, "CAN_ERROR"),
            (Effects::READS_ENV, "READS_ENV"),
            (Effects::WRITES_ENV, "WRITES_ENV"),
            (Effects::CALLS, "CALLS"),
            (Effects::ALLOCATES, "ALLOCATES"),
            (Effects::SAFEPOINT, "SAFEPOINT"),
            (Effects::SUSPENDS, "SUSPENDS"),
        ];
        write!(f, "Effects(")?;
        let mut first = true;
        for (flag, name) in flags {
            if self.contains(flag) {
                if !first {
                    write!(f, " | ")?;
                }
                write!(f, "{name}")?;
                first = false;
            }
        }
        write!(f, ")")
    }
}

// ---- operand descriptors ---------------------------------------------------

/// Compact 32-bit instruction word slot (`A` = bits 8..16, `B` = 16..24,
/// `C` = 24..32) or the relaxed/control-flow `Extra` field (jump offset/target
/// encoded in the instruction immediate/wide form).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperandSlot {
    A,
    B,
    C,
    Extra,
}

impl OperandSlot {
    pub const fn name(self) -> &'static str {
        match self {
            OperandSlot::A => "a",
            OperandSlot::B => "b",
            OperandSlot::C => "c",
            OperandSlot::Extra => "extra",
        }
    }
}

/// Semantic operand kind for a core ISA operation.
///
/// Value registers use [`OperandKind::Register`]; all other kinds describe
/// frame slots or side-table/immediate descriptors resolved by the encoder,
/// decoder, verifier, and disassembler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperandKind {
    /// Frame register index.
    Register,
    /// Register or constant-pool operand (Lua-style RK operand): compact
    /// high-bit set encodes a small constant index; WIDE raw operands use
    /// the top bit as the constant flag.
    RegisterOrConst,
    /// Base register of a contiguous frame register block.
    RegisterBase,
    /// Exclusive end register index (`0` means frame end for `CLEAR_TEMPS`).
    RegisterEnd,
    /// Frame-local variable slot.
    LocalSlot,
    /// Module-global slot.
    GlobalSlot,
    /// Closure capture index.
    CaptureIndex,
    /// Dense import slot (may be `IMPORT_SLOT_NONE` sentinel).
    ImportSlot,
    /// Index into `Proto::names`.
    NameIndex,
    /// Index into `Proto::constants`.
    ConstIndex,
    /// Child proto id.
    ProtoIndex,
    /// Parameter index (bound-parameter prologue tests).
    ParamIndex,
    /// Try-state id.
    TryId,
    /// Non-local flow kind literal (`1` break, `2` continue, `3` continue from
    /// finally).
    FlowKind,
    /// `MAKE_LIST` operand/element descriptor index.
    ListDesc,
    /// `MAKE_MAP` entry descriptor index.
    MapDesc,
    /// `GET_ATTR` resolved attribute/export/step descriptor index.
    AttrDesc,
    /// `GET_INDEX` resolved index descriptor index.
    IndexDesc,
    /// `SLICE` bounds descriptor index.
    SliceDesc,
    /// `FORMAT` parts descriptor index.
    FormatDesc,
    /// `CALL` callee/args descriptor index (callee kind is inside the
    /// descriptor: register, builtin id, import slot, local/global, host).
    CallDesc,
    /// `METHOD_CALL` receiver/method/args descriptor index.
    MethodDesc,
    /// `ASSIGN_PLACE` place + rhs descriptor index.
    AssignDesc,
    /// `BIND_PATTERN` / `TEST_PATTERN` pattern descriptor index.
    PatternDesc,
    /// `CONSTRUCT` head/fields descriptor index.
    ConstructDesc,
    /// `RESOLVE_VARIANT_HEAD` variant-check descriptor index.
    VariantHeadDesc,
    /// `DISPATCH_FINALLY` completion descriptor index.
    FinallyDesc,
    /// `FOR_NEXT` loop descriptor index.
    ForDesc,
    /// `RAISE` kind/message descriptor index.
    RaiseDesc,
    /// Unified `BIND_CAUGHT` binding-target descriptor (local, global, or
    /// imported target).
    BindingTargetDesc,
    /// Control-flow jump offset/target (compact relative or relaxed
    /// wide/absolute encoding; absolute jump opcodes are not separate ops).
    JumpTarget,
}

/// Direction/role of an operand descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperandRole {
    /// Reads a register, slot, capture, or descriptor source.
    Read,
    /// Writes a register, slot, or binding target.
    Write,
    /// Reads and updates a register block or state location.
    ReadWrite,
    /// Side-table or immediate metadata index.
    Descriptor,
    /// Control-flow target/offset or flow-kind literal.
    Control,
}

/// Descriptor for one operand of a core operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OperandDesc {
    /// Short operand name used in docs/schema tooling.
    pub name: &'static str,
    /// Compact word slot or relaxed/control field.
    pub slot: OperandSlot,
    /// Operand source/encoding kind.
    pub kind: OperandKind,
    /// Read/write/descriptor/control role.
    pub role: OperandRole,
}

const fn operand(
    name: &'static str,
    slot: OperandSlot,
    kind: OperandKind,
    role: OperandRole,
) -> OperandDesc {
    OperandDesc {
        name,
        slot,
        kind,
        role,
    }
}

// ---- result ownership ------------------------------------------------------

/// Ownership classes from IR.md "Ownership classes".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwnershipClass {
    /// Numbers, bools, none, and builtin/interned scalar descriptors.
    Scalar,
    /// Strings, bytes, lists, maps, records/enums with owning payloads,
    /// closures, and errors containing owned data (affine, deterministic drop).
    Owned,
    /// `cell`, `task`, `channel`, and host shared handles.
    SharedHandle,
}

impl OwnershipClass {
    pub const fn name(self) -> &'static str {
        match self {
            OwnershipClass::Scalar => "scalar",
            OwnershipClass::Owned => "owned",
            OwnershipClass::SharedHandle => "shared_handle",
        }
    }
}

/// Result count ownership classification for a core operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResultOwnership {
    /// Operation has no result value.
    None,
    /// Result is statically known to be a scalar.
    Scalar,
    /// Result is statically known to be owned (fresh or transferred heap value).
    Owned,
    /// Result is statically known to be a shared handle.
    SharedHandle,
    /// Result's ownership class depends on the runtime value (scalar, owned,
    /// or shared handle); consumers must apply full linear/shared-handle rules.
    Dynamic,
}

impl ResultOwnership {
    /// Fixed [`OwnershipClass`] when the schema can determine one statically.
    pub const fn fixed_class(self) -> Option<OwnershipClass> {
        match self {
            ResultOwnership::Scalar => Some(OwnershipClass::Scalar),
            ResultOwnership::Owned => Some(OwnershipClass::Owned),
            ResultOwnership::SharedHandle => Some(OwnershipClass::SharedHandle),
            ResultOwnership::None | ResultOwnership::Dynamic => None,
        }
    }

    /// Whether the operation produces a result value (fixed or dynamic class).
    pub const fn has_result(self) -> bool {
        !matches!(self, ResultOwnership::None)
    }
}

// ---- core op enum ----------------------------------------------------------

/// The 73 core ISA opcode bytes in stable numeric order (0..=72).
///
/// Variant identifiers are CamelCase; [`CoreOp::name`] returns the exact
/// uppercase IR.md opcode name. `Wide = 0` is the encoding escape prefix; the
/// remaining values 1..=72 are the 72 semantic operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum CoreOp {
    Wide = 0,
    LoadConst = 1,
    LoadNone = 2,
    LoadTrue = 3,
    LoadFalse = 4,
    LoadLocal = 5,
    StoreLocal = 6,
    LoadCapture = 7,
    LoadGlobal = 8,
    StoreGlobal = 9,
    LoadImport = 10,
    LoadName = 11,
    LoadUndefined = 12,
    ClearTemps = 13,
    MoveReg = 14,
    UnaryNeg = 15,
    UnaryNot = 16,
    UnaryBitNot = 17,
    Add = 18,
    Sub = 19,
    Mul = 20,
    Div = 21,
    Rem = 22,
    Pow = 23,
    BitAnd = 24,
    BitOr = 25,
    BitXor = 26,
    Shl = 27,
    Shr = 28,
    Eq = 29,
    NotEq = 30,
    Lt = 31,
    LtEq = 32,
    Gt = 33,
    GtEq = 34,
    In = 35,
    Truthy = 36,
    Jump = 37,
    JumpIfFalse = 38,
    JumpIfBound = 39,
    LoopJump = 40,
    Call = 41,
    MethodCall = 42,
    MakeClosure = 43,
    Await = 44,
    Return = 45,
    ReturnNone = 46,
    MakeList = 47,
    MakeMap = 48,
    ValidateMapKey = 49,
    GetAttr = 50,
    GetIndex = 51,
    Slice = 52,
    Format = 53,
    Construct = 54,
    AssignPlace = 55,
    BindPattern = 56,
    TestPattern = 57,
    NoMatch = 58,
    ResolveVariantHead = 59,
    SetTryNormal = 60,
    SetTryReturn = 61,
    SetTryJump = 62,
    DispatchFinally = 63,
    ClearCaught = 64,
    BindCaught = 65,
    Throw = 66,
    Raise = 67,
    FlowBreak = 68,
    FlowContinue = 69,
    FlowReturn = 70,
    ForPrepare = 71,
    ForNext = 72,
}

/// Metadata schema for one core ISA opcode byte.
#[derive(Debug, Clone, Copy)]
pub struct CoreOpMeta {
    /// Enum variant for this opcode.
    pub op: CoreOp,
    /// Stable opcode byte value (0..=72), equal to `op.opcode()`.
    pub opcode: u8,
    /// Exact IR.md opcode name (e.g. `ADD`, `UNARY_BITNOT`, `WIDE`).
    pub name: &'static str,
    /// IR.md category.
    pub category: OpCategory,
    /// Fixed effect-classification flags.
    pub effects: Effects,
    /// Operand layout descriptors in operand order.
    pub operands: &'static [OperandDesc],
    /// Number of value results the operation defines (0 or 1 for the core ISA).
    pub result_count: u8,
    /// Result ownership classification (when applicable).
    pub result_ownership: ResultOwnership,
    /// Short semantic summary.
    pub doc: &'static str,
}

// Common effect combinations used by the table below.
const E_PURE: Effects = Effects::PURE;
const E_CAN_ERROR: Effects = Effects::CAN_ERROR;
const E_READS_ENV: Effects = Effects::READS_ENV;
const E_WRITES_ENV: Effects = Effects::WRITES_ENV;
const E_SAFEPOINT: Effects = Effects::SAFEPOINT;

/// Conservative host-call barrier set: `CALL`/`METHOD_CALL`, and operations
/// whose descriptors can name host property/iterator callbacks (`GET_ATTR`,
/// `CONSTRUCT`, `FOR_NEXT`). `SUSPENDS` is intentionally reserved for `AWAIT`:
/// calling an async function lazily builds a task without suspending the
/// caller, while `AWAIT` is the suspension boundary.
const E_HOST_CALL_BARRIER: Effects = Effects::CAN_ERROR
    .union(Effects::READS_ENV)
    .union(Effects::WRITES_ENV)
    .union(Effects::CALLS)
    .union(Effects::ALLOCATES)
    .union(Effects::SAFEPOINT);

/// Complete metadata for all 73 core opcode bytes, indexed by opcode value.
pub static CORE_OPS: [CoreOpMeta; CORE_OPCODE_COUNT] = [
    // ---- Encoding (1) -----------------------------------------------------
    CoreOpMeta {
        op: CoreOp::Wide,
        opcode: 0,
        name: "WIDE",
        category: OpCategory::Encoding,
        effects: E_PURE,
        operands: &[],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Encoding escape prefix: widens one compact operand slot with a following raw 32-bit word; not a runtime semantic operation.",
    },
    // ---- Loads/stores/frame (14) -----------------------------------------
    CoreOpMeta {
        op: CoreOp::LoadConst,
        opcode: 1,
        name: "LOAD_CONST",
        category: OpCategory::LoadsStoresFrame,
        effects: E_PURE,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("const_idx", OperandSlot::B, OperandKind::ConstIndex, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Clone constant-pool entry b into destination register a.",
    },
    CoreOpMeta {
        op: CoreOp::LoadNone,
        opcode: 2,
        name: "LOAD_NONE",
        category: OpCategory::LoadsStoresFrame,
        effects: E_PURE,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Load none into destination register a.",
    },
    CoreOpMeta {
        op: CoreOp::LoadTrue,
        opcode: 3,
        name: "LOAD_TRUE",
        category: OpCategory::LoadsStoresFrame,
        effects: E_PURE,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Load true into destination register a.",
    },
    CoreOpMeta {
        op: CoreOp::LoadFalse,
        opcode: 4,
        name: "LOAD_FALSE",
        category: OpCategory::LoadsStoresFrame,
        effects: E_PURE,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Load false into destination register a.",
    },
    CoreOpMeta {
        op: CoreOp::LoadLocal,
        opcode: 5,
        name: "LOAD_LOCAL",
        category: OpCategory::LoadsStoresFrame,
        effects: E_CAN_ERROR.union(E_READS_ENV),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("slot", OperandSlot::B, OperandKind::LocalSlot, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Copy frame-local slot b into register a; errors if the local is uninitialized.",
    },
    CoreOpMeta {
        op: CoreOp::StoreLocal,
        opcode: 6,
        name: "STORE_LOCAL",
        category: OpCategory::LoadsStoresFrame,
        effects: E_WRITES_ENV,
        operands: &[
            operand("slot", OperandSlot::A, OperandKind::LocalSlot, OperandRole::Write),
            operand("src", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Copy register b into frame-local slot a.",
    },
    CoreOpMeta {
        op: CoreOp::LoadCapture,
        opcode: 7,
        name: "LOAD_CAPTURE",
        category: OpCategory::LoadsStoresFrame,
        effects: E_CAN_ERROR.union(E_READS_ENV),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("idx", OperandSlot::B, OperandKind::CaptureIndex, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Copy capture index b into register a; errors if the capture is uninitialized.",
    },
    CoreOpMeta {
        op: CoreOp::LoadGlobal,
        opcode: 8,
        name: "LOAD_GLOBAL",
        category: OpCategory::LoadsStoresFrame,
        effects: E_CAN_ERROR.union(E_READS_ENV),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("slot", OperandSlot::B, OperandKind::GlobalSlot, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Copy module-global slot b into register a; errors if the global is undefined.",
    },
    CoreOpMeta {
        op: CoreOp::StoreGlobal,
        opcode: 9,
        name: "STORE_GLOBAL",
        category: OpCategory::LoadsStoresFrame,
        effects: E_WRITES_ENV,
        operands: &[
            operand("slot", OperandSlot::A, OperandKind::GlobalSlot, OperandRole::Write),
            operand("src", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Move register b into module-global slot a.",
    },
    CoreOpMeta {
        op: CoreOp::LoadImport,
        opcode: 10,
        name: "LOAD_IMPORT",
        category: OpCategory::LoadsStoresFrame,
        effects: E_CAN_ERROR.union(E_READS_ENV),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("import_slot", OperandSlot::B, OperandKind::ImportSlot, OperandRole::Descriptor),
            operand("name_idx", OperandSlot::C, OperandKind::NameIndex, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Load read-only import binding b/name c into register a, with name fallback and undefined-import errors.",
    },
    CoreOpMeta {
        op: CoreOp::LoadName,
        opcode: 11,
        name: "LOAD_NAME",
        category: OpCategory::LoadsStoresFrame,
        effects: E_CAN_ERROR.union(E_READS_ENV),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("name_idx", OperandSlot::B, OperandKind::NameIndex, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Resolve a name dynamically from module globals/imports/builtins into register a; errors when undefined.",
    },
    CoreOpMeta {
        op: CoreOp::LoadUndefined,
        opcode: 12,
        name: "LOAD_UNDEFINED",
        category: OpCategory::LoadsStoresFrame,
        effects: E_CAN_ERROR,
        operands: &[
            operand("name_idx", OperandSlot::A, OperandKind::NameIndex, OperandRole::Descriptor),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Raise the undefined-variable error for name a (explicit unresolved-binding path).",
    },
    CoreOpMeta {
        op: CoreOp::ClearTemps,
        opcode: 13,
        name: "CLEAR_TEMPS",
        category: OpCategory::LoadsStoresFrame,
        effects: E_SAFEPOINT,
        operands: &[
            operand("base", OperandSlot::A, OperandKind::RegisterBase, OperandRole::ReadWrite),
            operand("end", OperandSlot::B, OperandKind::RegisterEnd, OperandRole::Read),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Clear temporary register range a..end (0 = frame end), dropping owned values at a statement boundary; scoped collector safepoint.",
    },
    CoreOpMeta {
        op: CoreOp::MoveReg,
        opcode: 14,
        name: "MOVE_REG",
        category: OpCategory::LoadsStoresFrame,
        effects: E_PURE,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("src", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Move register b into register a, leaving b unset (out-of-SSA transfer; ownership moves).",
    },
    // ---- Arithmetic/comparison/truthiness (22) ---------------------------
    CoreOpMeta {
        op: CoreOp::UnaryNeg,
        opcode: 15,
        name: "UNARY_NEG",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("src", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Numeric negation of register b into register a; type and integer-overflow errors.",
    },
    CoreOpMeta {
        op: CoreOp::UnaryNot,
        opcode: 16,
        name: "UNARY_NOT",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_PURE,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("src", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Logical negation of the truthiness of defined value b into register a.",
    },
    CoreOpMeta {
        op: CoreOp::UnaryBitNot,
        opcode: 17,
        name: "UNARY_BITNOT",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("src", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Bitwise complement of integer register b into register a; type errors.",
    },
    CoreOpMeta {
        op: CoreOp::Add,
        opcode: 18,
        name: "ADD",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR.union(Effects::ALLOCATES),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Addition b + c into a: numeric add or owned string/bytes/list concatenation; type and overflow errors.",
    },
    CoreOpMeta {
        op: CoreOp::Sub,
        opcode: 19,
        name: "SUB",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Numeric subtraction b - c into a; type and integer-overflow errors.",
    },
    CoreOpMeta {
        op: CoreOp::Mul,
        opcode: 20,
        name: "MUL",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR.union(Effects::ALLOCATES),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Multiplication b * c into a: numeric multiply or owned string/bytes/list repetition; type/range/overflow errors.",
    },
    CoreOpMeta {
        op: CoreOp::Div,
        opcode: 21,
        name: "DIV",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Numeric division b / c into a (float result); type and zero-division errors.",
    },
    CoreOpMeta {
        op: CoreOp::Rem,
        opcode: 22,
        name: "REM",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Numeric remainder b % c into a; type and zero-division errors.",
    },
    CoreOpMeta {
        op: CoreOp::Pow,
        opcode: 23,
        name: "POW",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Numeric exponentiation b ** c into a; type and integer-overflow errors.",
    },
    CoreOpMeta {
        op: CoreOp::BitAnd,
        opcode: 24,
        name: "BITAND",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Integer bitwise AND b & c into a; type errors.",
    },
    CoreOpMeta {
        op: CoreOp::BitOr,
        opcode: 25,
        name: "BITOR",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Integer bitwise OR b | c into a; type errors.",
    },
    CoreOpMeta {
        op: CoreOp::BitXor,
        opcode: 26,
        name: "BITXOR",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Integer bitwise XOR b ^ c into a; type errors.",
    },
    CoreOpMeta {
        op: CoreOp::Shl,
        opcode: 27,
        name: "SHL",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Integer left shift b << c into a; type and shift-count errors.",
    },
    CoreOpMeta {
        op: CoreOp::Shr,
        opcode: 28,
        name: "SHR",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Integer right shift b >> c into a; type and shift-count errors.",
    },
    CoreOpMeta {
        op: CoreOp::Eq,
        opcode: 29,
        name: "EQ",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_PURE,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Structural equality b == c into bool register a; defined operands cannot error.",
    },
    CoreOpMeta {
        op: CoreOp::NotEq,
        opcode: 30,
        name: "NOT_EQ",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_PURE,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Structural inequality b != c into bool register a; defined operands cannot error.",
    },
    CoreOpMeta {
        op: CoreOp::Lt,
        opcode: 31,
        name: "LT",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Ordered comparison b < c into bool register a; type/NaN errors.",
    },
    CoreOpMeta {
        op: CoreOp::LtEq,
        opcode: 32,
        name: "LT_EQ",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Ordered comparison b <= c into bool register a; type/NaN errors.",
    },
    CoreOpMeta {
        op: CoreOp::Gt,
        opcode: 33,
        name: "GT",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Ordered comparison b > c into bool register a; type/NaN errors.",
    },
    CoreOpMeta {
        op: CoreOp::GtEq,
        opcode: 34,
        name: "GT_EQ",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Ordered comparison b >= c into bool register a; type/NaN errors.",
    },
    CoreOpMeta {
        op: CoreOp::In,
        opcode: 35,
        name: "IN",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_CAN_ERROR,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("lhs", OperandSlot::B, OperandKind::RegisterOrConst, OperandRole::Read),
            operand("rhs", OperandSlot::C, OperandKind::RegisterOrConst, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Membership test b in c into bool register a; type and invalid-key errors.",
    },
    CoreOpMeta {
        op: CoreOp::Truthy,
        opcode: 36,
        name: "TRUTHY",
        category: OpCategory::ArithmeticComparisonTruthiness,
        effects: E_PURE,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("src", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Write the truthiness of defined value b as bool into register a.",
    },
    // ---- Control flow (4) -------------------------------------------------
    CoreOpMeta {
        op: CoreOp::Jump,
        opcode: 37,
        name: "JUMP",
        category: OpCategory::ControlFlow,
        effects: E_PURE,
        operands: &[
            operand("target", OperandSlot::Extra, OperandKind::JumpTarget, OperandRole::Control),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Unconditional jump to target (compact relative or relaxed wide/absolute encoding).",
    },
    CoreOpMeta {
        op: CoreOp::JumpIfFalse,
        opcode: 38,
        name: "JUMP_IF_FALSE",
        category: OpCategory::ControlFlow,
        effects: E_PURE,
        operands: &[
            operand("cond", OperandSlot::A, OperandKind::Register, OperandRole::Read),
            operand("target", OperandSlot::Extra, OperandKind::JumpTarget, OperandRole::Control),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Branch to target when the truthiness of defined condition register a is false.",
    },
    CoreOpMeta {
        op: CoreOp::JumpIfBound,
        opcode: 39,
        name: "JUMP_IF_BOUND",
        category: OpCategory::ControlFlow,
        effects: E_PURE,
        operands: &[
            operand("param_idx", OperandSlot::A, OperandKind::ParamIndex, OperandRole::Descriptor),
            operand("target", OperandSlot::Extra, OperandKind::JumpTarget, OperandRole::Control),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Branch to target when parameter slot a was supplied at the call site (default prologue).",
    },
    CoreOpMeta {
        op: CoreOp::LoopJump,
        opcode: 40,
        name: "LOOP_JUMP",
        category: OpCategory::ControlFlow,
        effects: E_CAN_ERROR.union(E_SAFEPOINT),
        operands: &[
            operand("target", OperandSlot::Extra, OperandKind::JumpTarget, OperandRole::Control),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Loop back-edge jump to target; delivers pending cancellation at a cooperative safepoint.",
    },
    // ---- Calls/closures/async/returns (6) --------------------------------
    CoreOpMeta {
        op: CoreOp::Call,
        opcode: 41,
        name: "CALL",
        category: OpCategory::CallsClosuresAsyncReturns,
        effects: E_HOST_CALL_BARRIER,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("call_desc", OperandSlot::B, OperandKind::CallDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Call the callee described by call descriptor b (register, builtin, import, local/global, host) with arguments, writing result a.",
    },
    CoreOpMeta {
        op: CoreOp::MethodCall,
        opcode: 42,
        name: "METHOD_CALL",
        category: OpCategory::CallsClosuresAsyncReturns,
        effects: E_HOST_CALL_BARRIER,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("method_desc", OperandSlot::B, OperandKind::MethodDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Invoke the method/receiver described by method descriptor b, writing result a; may mutate places/handles.",
    },
    CoreOpMeta {
        op: CoreOp::MakeClosure,
        opcode: 43,
        name: "MAKE_CLOSURE",
        category: OpCategory::CallsClosuresAsyncReturns,
        effects: E_READS_ENV.union(Effects::ALLOCATES),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("proto_id", OperandSlot::B, OperandKind::ProtoIndex, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Owned,
        doc: "Allocate a closure over child proto b capturing the current local/capture environment into register a.",
    },
    CoreOpMeta {
        op: CoreOp::Await,
        opcode: 44,
        name: "AWAIT",
        category: OpCategory::CallsClosuresAsyncReturns,
        effects: Effects::CAN_ERROR
            .union(Effects::READS_ENV)
            .union(Effects::WRITES_ENV)
            .union(Effects::SAFEPOINT)
            .union(Effects::SUSPENDS),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("task", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Await task b and write its result into register a; suspension boundary that may suspend, error, or deliver cancellation.",
    },
    CoreOpMeta {
        op: CoreOp::Return,
        opcode: 45,
        name: "RETURN",
        category: OpCategory::CallsClosuresAsyncReturns,
        effects: E_PURE,
        operands: &[
            operand("value", OperandSlot::A, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Return value register a from the current function frame (ownership transfers to caller).",
    },
    CoreOpMeta {
        op: CoreOp::ReturnNone,
        opcode: 46,
        name: "RETURN_NONE",
        category: OpCategory::CallsClosuresAsyncReturns,
        effects: E_PURE,
        operands: &[],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Return none from the current function frame.",
    },
    // ---- Collections/objects/formatting (7) ------------------------------
    CoreOpMeta {
        op: CoreOp::MakeList,
        opcode: 47,
        name: "MAKE_LIST",
        category: OpCategory::CollectionsObjectsFormatting,
        effects: Effects::ALLOCATES,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("list_desc", OperandSlot::B, OperandKind::ListDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Owned,
        doc: "Allocate a list from resolved element operands in descriptor b into register a.",
    },
    CoreOpMeta {
        op: CoreOp::MakeMap,
        opcode: 48,
        name: "MAKE_MAP",
        category: OpCategory::CollectionsObjectsFormatting,
        effects: E_CAN_ERROR.union(Effects::ALLOCATES),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("map_desc", OperandSlot::B, OperandKind::MapDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Owned,
        doc: "Allocate a map from ordered key/value descriptors in b into register a; validates keys.",
    },
    CoreOpMeta {
        op: CoreOp::ValidateMapKey,
        opcode: 49,
        name: "VALIDATE_MAP_KEY",
        category: OpCategory::CollectionsObjectsFormatting,
        effects: E_CAN_ERROR,
        operands: &[
            operand("key", OperandSlot::A, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Validate register a as a legal map key (rejects NaN/invalid keys).",
    },
    CoreOpMeta {
        op: CoreOp::GetAttr,
        opcode: 50,
        name: "GET_ATTR",
        category: OpCategory::CollectionsObjectsFormatting,
        effects: E_HOST_CALL_BARRIER,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("obj", OperandSlot::B, OperandKind::Register, OperandRole::Read),
            operand("attr_desc", OperandSlot::C, OperandKind::AttrDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Read attribute/export described by descriptor c from object b into register a; errors on missing/unsupported attributes and host property callbacks may run host code.",
    },
    CoreOpMeta {
        op: CoreOp::GetIndex,
        opcode: 51,
        name: "GET_INDEX",
        category: OpCategory::CollectionsObjectsFormatting,
        effects: E_CAN_ERROR.union(Effects::ALLOCATES),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("obj", OperandSlot::B, OperandKind::Register, OperandRole::Read),
            operand("index_desc", OperandSlot::C, OperandKind::IndexDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Read resolved index descriptor c from object b into register a; bounds/key/type errors (non-ASCII string chars may allocate).",
    },
    CoreOpMeta {
        op: CoreOp::Slice,
        opcode: 52,
        name: "SLICE",
        category: OpCategory::CollectionsObjectsFormatting,
        effects: E_CAN_ERROR.union(Effects::ALLOCATES),
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("obj", OperandSlot::B, OperandKind::Register, OperandRole::Read),
            operand("slice_desc", OperandSlot::C, OperandKind::SliceDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Owned,
        doc: "Create an owned snapshot slice of object b according to slice descriptor c into register a; bounds/step errors.",
    },
    CoreOpMeta {
        op: CoreOp::Format,
        opcode: 53,
        name: "FORMAT",
        category: OpCategory::CollectionsObjectsFormatting,
        effects: Effects::ALLOCATES,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("format_desc", OperandSlot::B, OperandKind::FormatDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Owned,
        doc: "Build an owned formatted string from descriptor b (literal text + interpolated registers) into register a.",
    },
    // ---- Construction/assignment/patterns (6) ----------------------------
    CoreOpMeta {
        op: CoreOp::Construct,
        opcode: 54,
        name: "CONSTRUCT",
        category: OpCategory::ConstructionAssignmentPatterns,
        effects: E_HOST_CALL_BARRIER,
        operands: &[
            operand("dst", OperandSlot::A, OperandKind::Register, OperandRole::Write),
            operand("construct_desc", OperandSlot::B, OperandKind::ConstructDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Owned,
        doc: "Construct a record/enum value from head/field descriptor b into register a; field/type errors and host-named heads may run host code.",
    },
    CoreOpMeta {
        op: CoreOp::AssignPlace,
        opcode: 55,
        name: "ASSIGN_PLACE",
        category: OpCategory::ConstructionAssignmentPatterns,
        effects: Effects::CAN_ERROR
            .union(Effects::READS_ENV)
            .union(Effects::WRITES_ENV)
            .union(Effects::ALLOCATES),
        operands: &[
            operand("assign_desc", OperandSlot::A, OperandKind::AssignDesc, OperandRole::Descriptor),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Assign the rhs to the place described by descriptor a (local/global/capture/import/index/attr path); immutable-target/type/key errors; COW mutation may allocate.",
    },
    CoreOpMeta {
        op: CoreOp::BindPattern,
        opcode: 56,
        name: "BIND_PATTERN",
        category: OpCategory::ConstructionAssignmentPatterns,
        effects: E_CAN_ERROR.union(E_WRITES_ENV),
        operands: &[
            operand("pattern_desc", OperandSlot::A, OperandKind::PatternDesc, OperandRole::Descriptor),
            operand("value", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Destructure value register b using pattern descriptor a and write its binding targets; shape/immutable-target errors.",
    },
    CoreOpMeta {
        op: CoreOp::TestPattern,
        opcode: 57,
        name: "TEST_PATTERN",
        category: OpCategory::ConstructionAssignmentPatterns,
        effects: E_CAN_ERROR.union(E_WRITES_ENV),
        operands: &[
            operand("pattern_desc", OperandSlot::A, OperandKind::PatternDesc, OperandRole::Descriptor),
            operand("value", OperandSlot::B, OperandKind::Register, OperandRole::Read),
            operand("dst", OperandSlot::C, OperandKind::Register, OperandRole::Write),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Scalar,
        doc: "Test value register b against pattern descriptor a, writing bool result c and performing bindings on a full match; immutable-target errors.",
    },
    CoreOpMeta {
        op: CoreOp::NoMatch,
        opcode: 58,
        name: "NO_MATCH",
        category: OpCategory::ConstructionAssignmentPatterns,
        effects: E_CAN_ERROR,
        operands: &[
            operand("value", OperandSlot::A, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Raise the catchable no-match error for unmatched value register a.",
    },
    CoreOpMeta {
        op: CoreOp::ResolveVariantHead,
        opcode: 59,
        name: "RESOLVE_VARIANT_HEAD",
        category: OpCategory::ConstructionAssignmentPatterns,
        effects: E_CAN_ERROR.union(Effects::ALLOCATES),
        operands: &[
            operand("head", OperandSlot::A, OperandKind::Register, OperandRole::Read),
            operand("variant_desc", OperandSlot::B, OperandKind::VariantHeadDesc, OperandRole::Descriptor),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Validate enum type in head register a and resolve/cache the variant field plan described by b; type/field errors.",
    },
    // ---- Exceptions/non-local flow (11) ----------------------------------
    CoreOpMeta {
        op: CoreOp::SetTryNormal,
        opcode: 60,
        name: "SET_TRY_NORMAL",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_WRITES_ENV,
        operands: &[
            operand("try_id", OperandSlot::A, OperandKind::TryId, OperandRole::Descriptor),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Record normal completion for try state a.",
    },
    CoreOpMeta {
        op: CoreOp::SetTryReturn,
        opcode: 61,
        name: "SET_TRY_RETURN",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_WRITES_ENV,
        operands: &[
            operand("try_id", OperandSlot::A, OperandKind::TryId, OperandRole::Descriptor),
            operand("value", OperandSlot::B, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Record return completion with value register b for try state a.",
    },
    CoreOpMeta {
        op: CoreOp::SetTryJump,
        opcode: 62,
        name: "SET_TRY_JUMP",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_WRITES_ENV,
        operands: &[
            operand("try_id", OperandSlot::A, OperandKind::TryId, OperandRole::Descriptor),
            operand("flow_kind", OperandSlot::B, OperandKind::FlowKind, OperandRole::Control),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Record break/continue completion (flow kind b: 1 break, 2 continue, 3 continue from finally) for try state a.",
    },
    CoreOpMeta {
        op: CoreOp::DispatchFinally,
        opcode: 63,
        name: "DISPATCH_FINALLY",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: Effects::CAN_ERROR
            .union(Effects::READS_ENV)
            .union(Effects::WRITES_ENV)
            .union(Effects::SAFEPOINT),
        operands: &[
            operand("finally_desc", OperandSlot::A, OperandKind::FinallyDesc, OperandRole::Descriptor),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Dispatch pending try completion described by descriptor a to normal/return/break/continue/error path; continue resume delivers cancellation safepoint.",
    },
    CoreOpMeta {
        op: CoreOp::ClearCaught,
        opcode: 64,
        name: "CLEAR_CAUGHT",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_WRITES_ENV,
        operands: &[],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Clear the frame's pending caught error value.",
    },
    CoreOpMeta {
        op: CoreOp::BindCaught,
        opcode: 65,
        name: "BIND_CAUGHT",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_CAN_ERROR.union(E_WRITES_ENV),
        operands: &[
            operand("target_desc", OperandSlot::A, OperandKind::BindingTargetDesc, OperandRole::Descriptor),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Take the caught error and bind it to the unified target descriptor a (local, global, or imported target); imported targets raise an immutable-binding error.",
    },
    CoreOpMeta {
        op: CoreOp::Throw,
        opcode: 66,
        name: "THROW",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_CAN_ERROR,
        operands: &[
            operand("value", OperandSlot::A, OperandKind::Register, OperandRole::Read),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Throw error/string value register a; non-error/string values raise a type error.",
    },
    CoreOpMeta {
        op: CoreOp::Raise,
        opcode: 67,
        name: "RAISE",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_CAN_ERROR,
        operands: &[
            operand("raise_desc", OperandSlot::A, OperandKind::RaiseDesc, OperandRole::Descriptor),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Raise the runtime error kind/message described by descriptor a.",
    },
    CoreOpMeta {
        op: CoreOp::FlowBreak,
        opcode: 68,
        name: "FLOW_BREAK",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_CAN_ERROR,
        operands: &[],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Non-local break completion escaping a function frame; raises the invalid-flow error.",
    },
    CoreOpMeta {
        op: CoreOp::FlowContinue,
        opcode: 69,
        name: "FLOW_CONTINUE",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_CAN_ERROR,
        operands: &[],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Non-local continue completion escaping a function frame; raises the invalid-flow error.",
    },
    CoreOpMeta {
        op: CoreOp::FlowReturn,
        opcode: 70,
        name: "FLOW_RETURN",
        category: OpCategory::ExceptionsNonLocalFlow,
        effects: E_CAN_ERROR,
        operands: &[],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Top-level return outside a function; raises the invalid-flow error.",
    },
    // ---- Iteration (2) ----------------------------------------------------
    CoreOpMeta {
        op: CoreOp::ForPrepare,
        opcode: 71,
        name: "FOR_PREPARE",
        category: OpCategory::Iteration,
        effects: E_CAN_ERROR.union(E_WRITES_ENV),
        operands: &[
            operand("base", OperandSlot::A, OperandKind::RegisterBase, OperandRole::ReadWrite),
        ],
        result_count: 0,
        result_ownership: ResultOwnership::None,
        doc: "Initialize iterator state for the loop over the iterable at base register a in the 4-register loop block; non-iterable type error.",
    },
    CoreOpMeta {
        op: CoreOp::ForNext,
        opcode: 72,
        name: "FOR_NEXT",
        category: OpCategory::Iteration,
        effects: E_HOST_CALL_BARRIER,
        operands: &[
            operand("base", OperandSlot::A, OperandKind::RegisterBase, OperandRole::ReadWrite),
            operand("for_desc", OperandSlot::B, OperandKind::ForDesc, OperandRole::Descriptor),
        ],
        result_count: 1,
        result_ownership: ResultOwnership::Dynamic,
        doc: "Advance the loop state at base a using descriptor b, bind the next item to the loop target (or branch to done); may run host iterator step, clear temps, and deliver back-edge cancellation safepoint.",
    },
];

// ---- core op impls / lookups ----------------------------------------------

impl CoreOp {
    /// All 73 core operations in stable opcode order.
    pub const ALL: [CoreOp; CORE_OPCODE_COUNT] = [
        CoreOp::Wide,
        CoreOp::LoadConst,
        CoreOp::LoadNone,
        CoreOp::LoadTrue,
        CoreOp::LoadFalse,
        CoreOp::LoadLocal,
        CoreOp::StoreLocal,
        CoreOp::LoadCapture,
        CoreOp::LoadGlobal,
        CoreOp::StoreGlobal,
        CoreOp::LoadImport,
        CoreOp::LoadName,
        CoreOp::LoadUndefined,
        CoreOp::ClearTemps,
        CoreOp::MoveReg,
        CoreOp::UnaryNeg,
        CoreOp::UnaryNot,
        CoreOp::UnaryBitNot,
        CoreOp::Add,
        CoreOp::Sub,
        CoreOp::Mul,
        CoreOp::Div,
        CoreOp::Rem,
        CoreOp::Pow,
        CoreOp::BitAnd,
        CoreOp::BitOr,
        CoreOp::BitXor,
        CoreOp::Shl,
        CoreOp::Shr,
        CoreOp::Eq,
        CoreOp::NotEq,
        CoreOp::Lt,
        CoreOp::LtEq,
        CoreOp::Gt,
        CoreOp::GtEq,
        CoreOp::In,
        CoreOp::Truthy,
        CoreOp::Jump,
        CoreOp::JumpIfFalse,
        CoreOp::JumpIfBound,
        CoreOp::LoopJump,
        CoreOp::Call,
        CoreOp::MethodCall,
        CoreOp::MakeClosure,
        CoreOp::Await,
        CoreOp::Return,
        CoreOp::ReturnNone,
        CoreOp::MakeList,
        CoreOp::MakeMap,
        CoreOp::ValidateMapKey,
        CoreOp::GetAttr,
        CoreOp::GetIndex,
        CoreOp::Slice,
        CoreOp::Format,
        CoreOp::Construct,
        CoreOp::AssignPlace,
        CoreOp::BindPattern,
        CoreOp::TestPattern,
        CoreOp::NoMatch,
        CoreOp::ResolveVariantHead,
        CoreOp::SetTryNormal,
        CoreOp::SetTryReturn,
        CoreOp::SetTryJump,
        CoreOp::DispatchFinally,
        CoreOp::ClearCaught,
        CoreOp::BindCaught,
        CoreOp::Throw,
        CoreOp::Raise,
        CoreOp::FlowBreak,
        CoreOp::FlowContinue,
        CoreOp::FlowReturn,
        CoreOp::ForPrepare,
        CoreOp::ForNext,
    ];

    /// Stable numeric opcode byte (0..=72).
    pub const fn opcode(self) -> u8 {
        self as u8
    }

    /// Look up an operation by opcode byte; `None` for bytes outside 0..=72.
    #[inline]
    pub const fn from_opcode(opcode: u8) -> Option<CoreOp> {
        if (opcode as usize) < CORE_OPCODE_COUNT {
            Some(CORE_OPS[opcode as usize].op)
        } else {
            None
        }
    }

    /// Look up an operation by exact uppercase IR.md name.
    pub fn from_name(name: &str) -> Option<CoreOp> {
        CORE_OPS
            .iter()
            .find(|meta| meta.name == name)
            .map(|meta| meta.op)
    }

    /// Exact uppercase IR.md opcode name.
    pub fn name(self) -> &'static str {
        self.meta().name
    }

    /// Complete metadata record for this operation.
    pub fn meta(self) -> &'static CoreOpMeta {
        &CORE_OPS[self as usize]
    }

    /// Category for this operation.
    pub fn category(self) -> OpCategory {
        self.meta().category
    }

    /// Fixed effect flags for this operation.
    pub fn effects(self) -> Effects {
        self.meta().effects
    }

    /// Whether this is the encoding-only `WIDE` prefix rather than a
    /// semantic operation.
    pub const fn is_encoding_only(self) -> bool {
        matches!(self, CoreOp::Wide)
    }

    /// Whether this is one of the 72 semantic operations.
    pub const fn is_semantic(self) -> bool {
        !self.is_encoding_only()
    }
}

/// Metadata for a core opcode byte, or `None` if outside 0..=72.
pub fn core_op_meta(opcode: u8) -> Option<&'static CoreOpMeta> {
    CoreOp::from_opcode(opcode).map(CoreOp::meta)
}

/// Metadata for a core operation by exact uppercase name.
pub fn core_op_meta_by_name(name: &str) -> Option<&'static CoreOpMeta> {
    CoreOp::from_name(name).map(CoreOp::meta)
}

/// Core operation enum for an opcode byte, or `None` if not in the core ISA.
pub fn core_op_by_opcode(opcode: u8) -> Option<CoreOp> {
    CoreOp::from_opcode(opcode)
}

/// Core operation enum by exact uppercase name.
pub fn core_op_by_name(name: &str) -> Option<CoreOp> {
    CoreOp::from_name(name)
}

/// Exact core opcode name for an opcode byte, or `None` if not in the core ISA.
pub fn core_opcode_name(opcode: u8) -> Option<&'static str> {
    core_op_meta(opcode).map(|meta| meta.name)
}

/// Whether an opcode byte belongs to the core ISA allowlist (0..=72).
pub const fn is_core_opcode(opcode: u8) -> bool {
    (opcode as usize) < CORE_OPCODE_COUNT
}

/// Number of core opcode bytes in a category.
pub fn category_count(category: OpCategory) -> usize {
    CORE_OPS
        .iter()
        .filter(|meta| meta.category == category)
        .count()
}

/// Counts for every category in [`OpCategory::ALL`] order.
pub fn category_counts() -> [usize; OpCategory::ALL.len()] {
    let mut counts = [0usize; OpCategory::ALL.len()];
    for category in OpCategory::ALL {
        let index = category as usize;
        counts[index] = category_count(category);
    }
    counts
}

/// Number of core operations carrying all flags in `effects`.
pub fn ops_with_effect(effects: Effects) -> usize {
    CORE_OPS
        .iter()
        .filter(|meta| meta.effects.contains(effects))
        .count()
}

// ---- legacy opcode disposition --------------------------------------------

/// Disposition of a legacy opcode byte in the core ISA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LegacyDisposition {
    /// Survives unchanged as the same-named core operation (`WIDE` plus 71
    /// legacy semantic operations).
    Kept,
    /// The three legacy caught-binding variants collapse into the unified
    /// [`CoreOp::BindCaught`] with a binding-target descriptor.
    ReplacedByCore,
    /// Removed semantic operation with no replacement opcode; its effect moves
    /// to HIR/SSA lowering, descriptors, or optional backend encoding selection.
    Removed,
}

impl LegacyDisposition {
    pub const fn name(self) -> &'static str {
        match self {
            LegacyDisposition::Kept => "kept",
            LegacyDisposition::ReplacedByCore => "replaced_by_core",
            LegacyDisposition::Removed => "removed",
        }
    }
}

/// Disposition record for one legacy opcode byte (0..=120).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyOpDisposition {
    /// Legacy opcode byte (0..=120).
    pub opcode: u8,
    /// Exact historical legacy opcode name.
    pub name: &'static str,
    /// Mutually exclusive disposition.
    pub disposition: LegacyDisposition,
    /// Core opcode this legacy opcode maps to (`Some` for `Kept` and
    /// `ReplacedByCore`; `None` for `Removed`).
    pub core_op: Option<CoreOp>,
    /// Short replacement mechanism or reason.
    pub reason: &'static str,
}

/// Aggregate legacy disposition counts matching IR.md's arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyDispositionCounts {
    /// All legacy opcode bytes (121).
    pub total: usize,
    /// Legacy `WIDE` bytes (1).
    pub wide: usize,
    /// Legacy semantic opcode bytes (120).
    pub semantic: usize,
    /// Kept total including `WIDE` (72).
    pub kept_total: usize,
    /// Kept semantic operations (71).
    pub kept_semantic: usize,
    /// Caught-binding variants replaced by `BIND_CAUGHT` (3).
    pub replaced_by_core: usize,
    /// Removed semantic operations with no replacement (46).
    pub removed: usize,
    /// IR.md's disappearing semantic total: replaced + removed (49).
    pub disappeared_total: usize,
    /// New core semantic operations not in legacy (1: `BIND_CAUGHT`).
    pub new_core: usize,
}

/// Expected disposition counts (see module docs for the arithmetic).
pub const LEGACY_DISPOSITION_COUNTS: LegacyDispositionCounts =
    LegacyDispositionCounts {
        total: LEGACY_OPCODE_COUNT,
        wide: 1,
        semantic: LEGACY_SEMANTIC_OPCODE_COUNT,
        kept_total: LEGACY_KEPT_COUNT,
        kept_semantic: LEGACY_KEPT_SEMANTIC_COUNT,
        replaced_by_core: LEGACY_REPLACED_COUNT,
        removed: LEGACY_REMOVED_COUNT,
        disappeared_total: LEGACY_DISAPPEARED_COUNT,
        new_core: CORE_NEW_SEMANTIC_COUNT,
    };

const KEPT_REASON: &str = "kept unchanged as a core ISA opcode";
const CAUGHT_REPLACEMENT_REASON: &str =
    "collapsed into unified BIND_CAUGHT with a binding-target descriptor";

macro_rules! kept {
    ($opcode:expr, $name:literal, $core:expr) => {
        LegacyOpDisposition {
            opcode: $opcode,
            name: $name,
            disposition: LegacyDisposition::Kept,
            core_op: Some($core),
            reason: KEPT_REASON,
        }
    };
}

macro_rules! replaced {
    ($opcode:expr, $name:literal) => {
        LegacyOpDisposition {
            opcode: $opcode,
            name: $name,
            disposition: LegacyDisposition::ReplacedByCore,
            core_op: Some(CoreOp::BindCaught),
            reason: CAUGHT_REPLACEMENT_REASON,
        }
    };
}

macro_rules! removed {
    ($opcode:expr, $name:literal, $reason:literal) => {
        LegacyOpDisposition {
            opcode: $opcode,
            name: $name,
            disposition: LegacyDisposition::Removed,
            core_op: None,
            reason: $reason,
        }
    };
}

/// Complete disposition table for all 121 legacy opcode bytes (0..=120),
/// indexed by legacy opcode value.
pub static LEGACY_OPS: [LegacyOpDisposition; LEGACY_OPCODE_COUNT] = [
    kept!(0, "WIDE", CoreOp::Wide),
    kept!(1, "LOAD_CONST", CoreOp::LoadConst),
    kept!(2, "LOAD_NONE", CoreOp::LoadNone),
    kept!(3, "LOAD_TRUE", CoreOp::LoadTrue),
    kept!(4, "LOAD_FALSE", CoreOp::LoadFalse),
    kept!(5, "LOAD_LOCAL", CoreOp::LoadLocal),
    kept!(6, "STORE_LOCAL", CoreOp::StoreLocal),
    kept!(7, "LOAD_CAPTURE", CoreOp::LoadCapture),
    kept!(8, "LOAD_GLOBAL", CoreOp::LoadGlobal),
    kept!(9, "STORE_GLOBAL", CoreOp::StoreGlobal),
    kept!(10, "LOAD_IMPORT", CoreOp::LoadImport),
    kept!(11, "LOAD_NAME", CoreOp::LoadName),
    kept!(12, "LOAD_UNDEFINED", CoreOp::LoadUndefined),
    kept!(13, "CLEAR_TEMPS", CoreOp::ClearTemps),
    kept!(14, "UNARY_NEG", CoreOp::UnaryNeg),
    kept!(15, "UNARY_NOT", CoreOp::UnaryNot),
    kept!(16, "UNARY_BITNOT", CoreOp::UnaryBitNot),
    kept!(17, "ADD", CoreOp::Add),
    kept!(18, "SUB", CoreOp::Sub),
    kept!(19, "MUL", CoreOp::Mul),
    kept!(20, "DIV", CoreOp::Div),
    kept!(21, "REM", CoreOp::Rem),
    kept!(22, "POW", CoreOp::Pow),
    kept!(23, "BITAND", CoreOp::BitAnd),
    kept!(24, "BITOR", CoreOp::BitOr),
    kept!(25, "BITXOR", CoreOp::BitXor),
    kept!(26, "SHL", CoreOp::Shl),
    kept!(27, "SHR", CoreOp::Shr),
    kept!(28, "EQ", CoreOp::Eq),
    kept!(29, "NOT_EQ", CoreOp::NotEq),
    kept!(30, "LT", CoreOp::Lt),
    kept!(31, "LT_EQ", CoreOp::LtEq),
    kept!(32, "GT", CoreOp::Gt),
    kept!(33, "GT_EQ", CoreOp::GtEq),
    kept!(34, "IN", CoreOp::In),
    kept!(35, "JUMP", CoreOp::Jump),
    kept!(36, "JUMP_IF_FALSE", CoreOp::JumpIfFalse),
    kept!(37, "JUMP_IF_BOUND", CoreOp::JumpIfBound),
    kept!(38, "MAKE_LIST", CoreOp::MakeList),
    kept!(39, "MAKE_MAP", CoreOp::MakeMap),
    kept!(40, "VALIDATE_MAP_KEY", CoreOp::ValidateMapKey),
    kept!(41, "MAKE_CLOSURE", CoreOp::MakeClosure),
    kept!(42, "GET_ATTR", CoreOp::GetAttr),
    kept!(43, "GET_INDEX", CoreOp::GetIndex),
    kept!(44, "SLICE", CoreOp::Slice),
    kept!(45, "FORMAT", CoreOp::Format),
    kept!(46, "CALL", CoreOp::Call),
    kept!(47, "METHOD_CALL", CoreOp::MethodCall),
    kept!(48, "ASSIGN_PLACE", CoreOp::AssignPlace),
    kept!(49, "BIND_PATTERN", CoreOp::BindPattern),
    kept!(50, "CONSTRUCT", CoreOp::Construct),
    kept!(51, "RESOLVE_VARIANT_HEAD", CoreOp::ResolveVariantHead),
    kept!(52, "TEST_PATTERN", CoreOp::TestPattern),
    kept!(53, "NO_MATCH", CoreOp::NoMatch),
    kept!(54, "SET_TRY_NORMAL", CoreOp::SetTryNormal),
    kept!(55, "SET_TRY_RETURN", CoreOp::SetTryReturn),
    kept!(56, "SET_TRY_JUMP", CoreOp::SetTryJump),
    kept!(57, "DISPATCH_FINALLY", CoreOp::DispatchFinally),
    kept!(58, "CLEAR_CAUGHT", CoreOp::ClearCaught),
    replaced!(59, "BIND_CAUGHT_LOCAL"),
    replaced!(60, "BIND_CAUGHT_GLOBAL"),
    kept!(61, "THROW", CoreOp::Throw),
    kept!(62, "RETURN", CoreOp::Return),
    kept!(63, "RETURN_NONE", CoreOp::ReturnNone),
    kept!(64, "FLOW_BREAK", CoreOp::FlowBreak),
    kept!(65, "FLOW_CONTINUE", CoreOp::FlowContinue),
    kept!(66, "FLOW_RETURN", CoreOp::FlowReturn),
    kept!(67, "RAISE", CoreOp::Raise),
    kept!(68, "FOR_PREPARE", CoreOp::ForPrepare),
    kept!(69, "FOR_NEXT", CoreOp::ForNext),
    kept!(70, "TRUTHY", CoreOp::Truthy),
    replaced!(71, "BIND_CAUGHT_IMPORTED"),
    removed!(72, "CONSTRUCT_PREPARE", "moved into CONSTRUCT operand descriptors"),
    removed!(73, "CONSTRUCT_CHECK", "moved into CONSTRUCT operand descriptors"),
    removed!(74, "JUMP_IF_FALSE_ABS", "wide jump relaxation"),
    removed!(75, "JUMP_IF_BOUND_ABS", "wide jump relaxation"),
    kept!(76, "AWAIT", CoreOp::Await),
    kept!(77, "LOOP_JUMP", CoreOp::LoopJump),
    removed!(78, "FOR_RANGE_PREPARE", "HIR desugaring onto FOR_PREPARE/FOR_NEXT"),
    removed!(79, "FOR_RANGE_NEXT", "HIR desugaring onto FOR_PREPARE/FOR_NEXT"),
    removed!(80, "ADD_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(81, "SUB_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(82, "MUL_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(83, "DIV_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(84, "REM_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(85, "POW_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(86, "BITAND_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(87, "BITOR_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(88, "BITXOR_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(89, "SHL_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(90, "SHR_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(91, "EQ_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(92, "NOT_EQ_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(93, "LT_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(94, "LT_EQ_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(95, "GT_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(96, "GT_EQ_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(97, "IN_CONST", "constant materialization/encoding selection by lowering or optional backend peephole"),
    removed!(98, "JUMP_IF_CMP", "SSA branch/CFG simplification with explicit operands and plain JUMP_IF_FALSE"),
    removed!(99, "CALL_STATIC", "CALL with a callee descriptor"),
    removed!(100, "TEST_PATTERN_JUMP", "TEST_PATTERN plus JUMP_IF_FALSE"),
    removed!(101, "DEFAULT_CONST", "HIR/SSA parameter-prologue lowering"),
    removed!(102, "COMPOUND_GLOBAL", "HIR/SSA lowering of fused global self-arithmetic"),
    removed!(103, "GET_INDEX_CONST", "GET_INDEX with operand descriptors and strength reduction"),
    removed!(104, "GET_ATTR_PATH", "GET_ATTR with resolved export/step descriptors"),
    removed!(105, "RETURN_CONST", "HIR/SSA lowering"),
    removed!(106, "BIND_LOCALS", "HIR/SSA lowering"),
    removed!(107, "GET_INDEX_COMPUTED", "GET_INDEX with operand descriptors and strength reduction"),
    removed!(108, "BINARY_SRC", "explicit operands in SSA/lowering"),
    removed!(109, "GET_INDEX_PATH", "GET_INDEX with operand descriptors and strength reduction"),
    removed!(110, "JUMP_IF_VALUE", "SSA branch/CFG simplification with explicit operands and plain JUMP_IF_FALSE"),
    removed!(111, "JUMP_IF_CMP_CHAIN", "SSA branch/CFG simplification with explicit operands and plain JUMP_IF_FALSE"),
    removed!(112, "BINARY_PAIR_BRANCH", "SSA branch/CFG simplification with explicit operands and plain JUMP_IF_FALSE"),
    removed!(113, "GET_ATTR_EXPORT", "GET_ATTR with resolved export/step descriptors"),
    removed!(114, "FOR_ENUMERATE_PREPARE", "HIR desugaring onto FOR_PREPARE/FOR_NEXT"),
    removed!(115, "FOR_ENUMERATE_NEXT", "HIR desugaring onto FOR_PREPARE/FOR_NEXT"),
    removed!(116, "MAKE_LIST_SRC", "moved into MAKE_LIST operand descriptors"),
    removed!(117, "MAKE_MAP_SRC", "moved into MAKE_MAP operand descriptors"),
    removed!(118, "CLEAR_INLINE_TEMPS", "SSA inlining cleanup ranges"),
    kept!(119, "MOVE_REG", CoreOp::MoveReg),
    removed!(120, "INLINE_GUARD_GLOBAL", "SSA inlining guard paths"),
];

/// Disposition record for a legacy opcode byte, or `None` if outside 0..=120.
pub fn legacy_disposition(opcode: u8) -> Option<&'static LegacyOpDisposition> {
    LEGACY_OPS.get(opcode as usize)
}

/// Disposition record for a legacy opcode by exact name.
pub fn legacy_disposition_by_name(name: &str) -> Option<&'static LegacyOpDisposition> {
    LEGACY_OPS.iter().find(|entry| entry.name == name)
}

/// Count of legacy opcode bytes with the given disposition.
pub fn legacy_disposition_count(disposition: LegacyDisposition) -> usize {
    LEGACY_OPS
        .iter()
        .filter(|entry| entry.disposition == disposition)
        .count()
}

/// Compute disposition counts from [`LEGACY_OPS`].
pub fn legacy_disposition_counts() -> LegacyDispositionCounts {
    let kept_total = legacy_disposition_count(LegacyDisposition::Kept);
    let wide = LEGACY_OPS
        .iter()
        .filter(|entry| entry.opcode == 0 && entry.name == "WIDE")
        .count();
    let kept_semantic = kept_total.saturating_sub(wide);
    let replaced_by_core =
        legacy_disposition_count(LegacyDisposition::ReplacedByCore);
    let removed = legacy_disposition_count(LegacyDisposition::Removed);
    let new_core = CORE_OPS
        .iter()
        .filter(|meta| meta.op.is_semantic())
        .filter(|meta| {
            LEGACY_OPS
                .iter()
                .all(|legacy| legacy.disposition != LegacyDisposition::Kept
                    || legacy.core_op != Some(meta.op))
        })
        .count();
    LegacyDispositionCounts {
        total: LEGACY_OPS.len(),
        wide,
        semantic: LEGACY_OPS.len().saturating_sub(wide),
        kept_total,
        kept_semantic,
        replaced_by_core,
        removed,
        disappeared_total: replaced_by_core + removed,
        new_core,
    }
}

/// Number of legacy semantic opcodes that disappear in total (replaced +
/// removed; IR.md states 49).
pub fn legacy_disappeared_count() -> usize {
    legacy_disposition_count(LegacyDisposition::ReplacedByCore)
        + legacy_disposition_count(LegacyDisposition::Removed)
}

// ---- tests -----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn core_isa_has_exactly_73_unique_entries() {
        assert_eq!(CORE_OPCODE_COUNT, 73);
        assert_eq!(CORE_SEMANTIC_OPCODE_COUNT, 72);
        assert_eq!(CORE_OPS.len(), CORE_OPCODE_COUNT);
        assert_eq!(CoreOp::ALL.len(), CORE_OPCODE_COUNT);

        let mut names = HashSet::new();
        for (index, meta) in CORE_OPS.iter().enumerate() {
            let opcode = index as u8;
            assert_eq!(meta.opcode, opcode, "table index/opcode mismatch at {index}");
            assert_eq!(meta.op, CoreOp::ALL[index]);
            assert_eq!(meta.op.opcode(), opcode);
            assert_eq!(meta.op.name(), meta.name);
            assert!(std::ptr::eq(meta.op.meta(), meta));
            assert_eq!(CoreOp::from_opcode(opcode), Some(meta.op));
            assert_eq!(core_op_meta(opcode).map(|m| m.op), Some(meta.op));
            assert_eq!(core_op_by_opcode(opcode), Some(meta.op));
            assert_eq!(core_opcode_name(opcode), Some(meta.name));
            assert_eq!(CoreOp::from_name(meta.name), Some(meta.op));
            assert_eq!(core_op_by_name(meta.name), Some(meta.op));
            assert_eq!(core_op_meta_by_name(meta.name).map(|m| m.op), Some(meta.op));
            assert!(is_core_opcode(opcode));
            assert!(names.insert(meta.name), "duplicate core name {}", meta.name);
            assert!(!meta.doc.trim().is_empty());
        }
        assert_eq!(names.len(), CORE_OPCODE_COUNT);

        assert_eq!(CoreOp::from_opcode(73), None);
        assert_eq!(CoreOp::from_opcode(255), None);
        assert!(core_op_meta(73).is_none());
        assert_eq!(core_opcode_name(73), None);
        assert!(!is_core_opcode(73));
        assert!(!is_core_opcode(255));
        assert_eq!(CoreOp::from_name("NOT_AN_OP"), None);
        assert!(core_op_meta_by_name("not_an_op").is_none());

        assert!(CoreOp::Wide.is_encoding_only());
        assert!(!CoreOp::Wide.is_semantic());
        for op in CoreOp::ALL.iter().skip(1) {
            assert!(op.is_semantic());
            assert!(!op.is_encoding_only());
        }
    }

    #[test]
    fn core_opcodes_have_stable_values_and_exact_names() {
        let expected: &[(u8, CoreOp, &str)] = &[
            (0, CoreOp::Wide, "WIDE"),
            (1, CoreOp::LoadConst, "LOAD_CONST"),
            (14, CoreOp::MoveReg, "MOVE_REG"),
            (15, CoreOp::UnaryNeg, "UNARY_NEG"),
            (17, CoreOp::UnaryBitNot, "UNARY_BITNOT"),
            (36, CoreOp::Truthy, "TRUTHY"),
            (37, CoreOp::Jump, "JUMP"),
            (40, CoreOp::LoopJump, "LOOP_JUMP"),
            (41, CoreOp::Call, "CALL"),
            (44, CoreOp::Await, "AWAIT"),
            (47, CoreOp::MakeList, "MAKE_LIST"),
            (54, CoreOp::Construct, "CONSTRUCT"),
            (57, CoreOp::TestPattern, "TEST_PATTERN"),
            (65, CoreOp::BindCaught, "BIND_CAUGHT"),
            (72, CoreOp::ForNext, "FOR_NEXT"),
        ];
        for &(opcode, op, name) in expected {
            assert_eq!(op.opcode(), opcode);
            assert_eq!(op.name(), name);
            assert_eq!(CoreOp::from_opcode(opcode), Some(op));
            assert_eq!(CoreOp::from_name(name), Some(op));
            assert_eq!(CoreOp::ALL[opcode as usize], op);
        }
    }

    #[test]
    fn categories_match_ir_md_and_sum_to_73() {
        let expected: [(&str, usize); 9] = [
            ("encoding", 1),
            ("loads_stores_frame", 14),
            ("arithmetic_comparison_truthiness", 22),
            ("control_flow", 4),
            ("calls_closures_async_returns", 6),
            ("collections_objects_formatting", 7),
            ("construction_assignment_patterns", 6),
            ("exceptions_non_local_flow", 11),
            ("iteration", 2),
        ];
        assert_eq!(OpCategory::ALL.len(), expected.len());
        let mut total = 0usize;
        let mut semantic_total = 0usize;
        let counts = category_counts();
        for (index, category) in OpCategory::ALL.into_iter().enumerate() {
            assert_eq!(category.name(), expected[index].0);
            assert_eq!(category.declared_count(), expected[index].1);
            let count = category_count(category);
            assert_eq!(counts[index], count);
            assert_eq!(count, category.declared_count(), "category {category:?}");
            total += count;
            semantic_total += category.declared_semantic_count();
        }
        assert_eq!(total, CORE_OPCODE_COUNT);
        assert_eq!(total, 73);
        assert_eq!(semantic_total, CORE_SEMANTIC_OPCODE_COUNT);
        assert_eq!(semantic_total, 72);
        assert_eq!(category_count(OpCategory::Encoding), 1);
        assert_eq!(category_count(OpCategory::LoadsStoresFrame), 14);
        assert_eq!(category_count(OpCategory::ArithmeticComparisonTruthiness), 22);
        assert_eq!(category_count(OpCategory::ControlFlow), 4);
        assert_eq!(category_count(OpCategory::CallsClosuresAsyncReturns), 6);
        assert_eq!(category_count(OpCategory::CollectionsObjectsFormatting), 7);
        assert_eq!(category_count(OpCategory::ConstructionAssignmentPatterns), 6);
        assert_eq!(category_count(OpCategory::ExceptionsNonLocalFlow), 11);
        assert_eq!(category_count(OpCategory::Iteration), 2);
        for meta in &CORE_OPS {
            assert_eq!(meta.category, meta.op.category());
        }
    }

    #[test]
    fn effects_follow_classification_invariants() {
        for meta in &CORE_OPS {
            assert_eq!(meta.effects, meta.op.effects());
            if meta.effects.contains(Effects::PURE) {
                assert_eq!(
                    meta.effects,
                    Effects::PURE,
                    "{} mixes PURE with other effects: {:?}",
                    meta.name,
                    meta.effects
                );
            }
            if meta.op.is_semantic() {
                assert!(!meta.effects.is_empty(), "{} has no effects", meta.name);
            }
        }
        assert_eq!(CoreOp::Wide.effects(), Effects::PURE);

        // Representative flags required by the IR.md classification table.
        assert!(CoreOp::Call.effects().contains(Effects::CALLS));
        assert!(CoreOp::MethodCall.effects().contains(Effects::CALLS));
        assert!(CoreOp::Call.effects().contains(Effects::CAN_ERROR));
        assert!(CoreOp::Await.effects().contains(Effects::SUSPENDS));
        assert!(CoreOp::Await.effects().contains(Effects::SAFEPOINT));
        assert!(CoreOp::ClearTemps.effects().contains(Effects::SAFEPOINT));
        assert!(CoreOp::LoopJump.effects().contains(Effects::SAFEPOINT));
        assert!(CoreOp::MakeList.effects().contains(Effects::ALLOCATES));
        assert!(CoreOp::MakeMap.effects().contains(Effects::ALLOCATES));
        assert!(CoreOp::Slice.effects().contains(Effects::ALLOCATES));
        assert!(CoreOp::Format.effects().contains(Effects::ALLOCATES));
        assert!(CoreOp::LoadGlobal.effects().contains(Effects::READS_ENV));
        assert!(CoreOp::StoreGlobal.effects().contains(Effects::WRITES_ENV));
        assert!(CoreOp::Add.effects().contains(Effects::ALLOCATES));
        assert!(CoreOp::Mul.effects().contains(Effects::ALLOCATES));
        assert!(CoreOp::Truthy.effects().is_pure());
        assert!(CoreOp::Eq.effects().is_pure());
        assert!(CoreOp::UnaryNot.effects().is_pure());
        assert!(CoreOp::JumpIfFalse.effects().is_pure());

        // Every effect bit is exercised by at least one semantic op.
        for flag in [
            Effects::PURE,
            Effects::CAN_ERROR,
            Effects::READS_ENV,
            Effects::WRITES_ENV,
            Effects::CALLS,
            Effects::ALLOCATES,
            Effects::SAFEPOINT,
            Effects::SUSPENDS,
        ] {
            assert!(ops_with_effect(flag) > 0, "effect {flag:?} unused");
        }

        // Only AWAIT is a suspension boundary; CALL does not suspend by itself
        // (async calls lazily return a task value).
        let suspends: Vec<_> = CORE_OPS
            .iter()
            .filter(|meta| meta.effects.contains(Effects::SUSPENDS))
            .map(|meta| meta.op)
            .collect();
        assert_eq!(suspends, vec![CoreOp::Await]);

        let flag = Effects::CAN_ERROR.union(Effects::READS_ENV);
        assert!(flag.contains(Effects::CAN_ERROR));
        assert!(flag.contains(Effects::READS_ENV));
        assert!(!flag.contains(Effects::WRITES_ENV));
        assert_eq!(flag.bits(), Effects::CAN_ERROR.bits() | Effects::READS_ENV.bits());
        assert_eq!(Effects::CAN_ERROR | Effects::READS_ENV, flag);
        assert!(Effects::PURE.is_pure());
        assert!(!flag.is_pure());
        assert!(!Effects::NONE.is_pure());
    }

    #[test]
    fn operand_layouts_and_results_are_well_formed() {
        for meta in &CORE_OPS {
            let mut slots = HashSet::new();
            for operand in meta.operands {
                assert!(!operand.name.is_empty());
                assert!(
                    slots.insert(operand.slot),
                    "{} reuses operand slot {:?}",
                    meta.name,
                    operand.slot
                );
                if operand.kind == OperandKind::JumpTarget {
                    assert_eq!(operand.slot, OperandSlot::Extra);
                    assert_eq!(operand.role, OperandRole::Control);
                } else {
                    assert_ne!(operand.slot, OperandSlot::Extra);
                }
                if operand.kind == OperandKind::Register {
                    assert!(matches!(
                        operand.role,
                        OperandRole::Read | OperandRole::Write | OperandRole::ReadWrite
                    ));
                }
            }
            assert!(meta.result_count <= 1, "{} result_count", meta.name);
            assert_eq!(meta.result_ownership.has_result(), meta.result_count > 0);
            if meta.result_ownership == ResultOwnership::None {
                assert_eq!(meta.result_count, 0);
            }
            match meta.result_ownership {
                ResultOwnership::None | ResultOwnership::Dynamic => {
                    assert_eq!(meta.result_ownership.fixed_class(), None);
                }
                ResultOwnership::Scalar => {
                    assert_eq!(
                        meta.result_ownership.fixed_class(),
                        Some(OwnershipClass::Scalar)
                    );
                }
                ResultOwnership::Owned => {
                    assert_eq!(
                        meta.result_ownership.fixed_class(),
                        Some(OwnershipClass::Owned)
                    );
                }
                ResultOwnership::SharedHandle => {
                    assert_eq!(
                        meta.result_ownership.fixed_class(),
                        Some(OwnershipClass::SharedHandle)
                    );
                }
            }
        }

        assert!(CoreOp::Wide.meta().operands.is_empty());
        assert_eq!(CoreOp::Wide.meta().result_count, 0);
        assert_eq!(CoreOp::MakeList.meta().result_ownership, ResultOwnership::Owned);
        assert_eq!(CoreOp::MakeClosure.meta().result_ownership, ResultOwnership::Owned);
        assert_eq!(CoreOp::Slice.meta().result_ownership, ResultOwnership::Owned);
        assert_eq!(CoreOp::Format.meta().result_ownership, ResultOwnership::Owned);
        assert_eq!(CoreOp::Construct.meta().result_ownership, ResultOwnership::Owned);
        assert_eq!(CoreOp::Truthy.meta().result_ownership, ResultOwnership::Scalar);
        assert_eq!(CoreOp::TestPattern.meta().result_ownership, ResultOwnership::Scalar);
        assert_eq!(CoreOp::Call.meta().result_ownership, ResultOwnership::Dynamic);
        assert_eq!(CoreOp::BindCaught.meta().result_count, 0);
        assert_eq!(CoreOp::BindCaught.meta().operands.len(), 1);
        assert_eq!(
            CoreOp::BindCaught.meta().operands[0].kind,
            OperandKind::BindingTargetDesc
        );
        assert_eq!(CoreOp::Call.meta().operands[1].kind, OperandKind::CallDesc);
        assert_eq!(CoreOp::TestPattern.meta().operands.len(), 3);
        assert_eq!(
            CoreOp::Jump.meta().operands[0].kind,
            OperandKind::JumpTarget
        );
    }

    #[test]
    fn legacy_disposition_accounts_for_all_121_opcodes() {
        assert_eq!(LEGACY_OPS.len(), LEGACY_OPCODE_COUNT);
        assert_eq!(LEGACY_OPS.len(), 121);
        assert_eq!(LEGACY_SEMANTIC_OPCODE_COUNT, 120);

        let mut names = HashSet::new();
        for (index, entry) in LEGACY_OPS.iter().enumerate() {
            let opcode = index as u8;
            assert_eq!(entry.opcode, opcode, "legacy table index/opcode mismatch");
            assert!(names.insert(entry.name), "duplicate legacy name {}", entry.name);
            assert!(!entry.reason.trim().is_empty());
            assert_eq!(legacy_disposition(opcode), Some(entry));
            assert_eq!(legacy_disposition_by_name(entry.name), Some(entry));
            match entry.disposition {
                LegacyDisposition::Kept => {
                    let core = entry.core_op.expect("kept legacy op must map to a core op");
                    assert_eq!(core.name(), entry.name);
                }
                LegacyDisposition::ReplacedByCore => {
                    assert_eq!(entry.core_op, Some(CoreOp::BindCaught));
                }
                LegacyDisposition::Removed => {
                    assert_eq!(entry.core_op, None);
                }
            }
        }
        assert_eq!(names.len(), LEGACY_OPCODE_COUNT);
        assert_eq!(legacy_disposition(121), None);
        assert_eq!(legacy_disposition(255), None);
        assert_eq!(legacy_disposition_by_name("NOT_AN_OP"), None);
    }

    #[test]
    fn legacy_disposition_counts_match_ir_md() {
        let kept_total = legacy_disposition_count(LegacyDisposition::Kept);
        let replaced = legacy_disposition_count(LegacyDisposition::ReplacedByCore);
        let removed = legacy_disposition_count(LegacyDisposition::Removed);
        assert_eq!(kept_total, 72);
        assert_eq!(LEGACY_KEPT_COUNT, 72);
        assert_eq!(LEGACY_KEPT_SEMANTIC_COUNT, 71);
        assert_eq!(replaced, 3);
        assert_eq!(LEGACY_REPLACED_COUNT, 3);
        assert_eq!(removed, 46);
        assert_eq!(LEGACY_REMOVED_COUNT, 46);
        assert_eq!(legacy_disappeared_count(), 49);
        assert_eq!(LEGACY_DISAPPEARED_COUNT, 49);
        assert_eq!(OPCODE_NET_REDUCTION, 48);

        // Mutually exclusive partition of all 121 legacy bytes.
        assert_eq!(kept_total + replaced + removed, 121);
        assert_eq!(LEGACY_OPCODE_COUNT, 121);
        assert_eq!(kept_total + replaced + removed, LEGACY_OPCODE_COUNT);
        // Semantic legacy partition: WIDE is kept but not semantic.
        assert_eq!(71 + replaced + removed, 120);
        assert_eq!(
            LEGACY_KEPT_SEMANTIC_COUNT + replaced + removed,
            LEGACY_SEMANTIC_OPCODE_COUNT
        );
        // IR.md total disappeared = replaced caught variants + removed ops.
        assert_eq!(replaced + removed, 49);
        // 72 core semantic = 71 surviving legacy + 1 new BIND_CAUGHT.
        assert_eq!(
            LEGACY_KEPT_SEMANTIC_COUNT + CORE_NEW_SEMANTIC_COUNT,
            CORE_SEMANTIC_OPCODE_COUNT
        );

        let computed = legacy_disposition_counts();
        assert_eq!(computed, LEGACY_DISPOSITION_COUNTS);
        assert_eq!(computed.total, 121);
        assert_eq!(computed.wide, 1);
        assert_eq!(computed.semantic, 120);
        assert_eq!(computed.kept_total, 72);
        assert_eq!(computed.kept_semantic, 71);
        assert_eq!(computed.replaced_by_core, 3);
        assert_eq!(computed.removed, 46);
        assert_eq!(computed.disappeared_total, 49);
        assert_eq!(computed.new_core, 1);
    }

    #[test]
    fn legacy_disposition_matches_core_isa() {
        let mut kept_core_ops = HashSet::new();
        let mut kept_names = HashSet::new();
        for entry in &LEGACY_OPS {
            if entry.disposition == LegacyDisposition::Kept {
                let core = entry.core_op.expect("kept core mapping");
                assert!(kept_core_ops.insert(core));
                assert!(kept_names.insert(entry.name));
            }
        }
        assert_eq!(kept_core_ops.len(), 72);
        assert!(kept_core_ops.contains(&CoreOp::Wide));
        assert!(!kept_core_ops.contains(&CoreOp::BindCaught));
        assert_eq!(
            kept_core_ops.len(),
            CORE_OPCODE_COUNT - CORE_NEW_SEMANTIC_COUNT
        );

        // Exactly the 71 surviving legacy semantic ops + the new BIND_CAUGHT
        // make up all 72 semantic core ops.
        let mut core_ops: HashSet<CoreOp> = CoreOp::ALL.into_iter().collect();
        assert_eq!(core_ops.len(), CORE_OPCODE_COUNT);
        let new_ops: Vec<CoreOp> = core_ops
            .iter()
            .copied()
            .filter(|op| !kept_core_ops.contains(op))
            .collect();
        assert_eq!(new_ops, vec![CoreOp::BindCaught]);
        for op in kept_core_ops {
            assert!(core_ops.remove(&op));
        }
        assert_eq!(core_ops, HashSet::from([CoreOp::BindCaught]));

        // Every removed/replaced legacy name is absent from the core ISA,
        // except that the 3 caught-binding variants map to the new unified op.
        for entry in &LEGACY_OPS {
            match entry.disposition {
                LegacyDisposition::Kept => {
                    assert_eq!(CoreOp::from_name(entry.name), entry.core_op);
                }
                LegacyDisposition::ReplacedByCore => {
                    assert_eq!(CoreOp::from_name(entry.name), None);
                    assert_eq!(entry.core_op, Some(CoreOp::BindCaught));
                }
                LegacyDisposition::Removed => {
                    assert_eq!(entry.core_op, None);
                    assert_eq!(CoreOp::from_name(entry.name), None);
                }
            }
        }

        for name in [
            "BIND_CAUGHT_LOCAL",
            "BIND_CAUGHT_GLOBAL",
            "BIND_CAUGHT_IMPORTED",
        ] {
            let entry = legacy_disposition_by_name(name).expect("caught variant");
            assert_eq!(entry.disposition, LegacyDisposition::ReplacedByCore);
            assert_eq!(entry.core_op, Some(CoreOp::BindCaught));
        }
        assert_eq!(CoreOp::from_name("BIND_CAUGHT"), Some(CoreOp::BindCaught));

        // IR.md's explicit removal bullet sizes: 18 const-binary + 5 branch
        // fusion + 3 index + 2 attr + 4 loop + 4 collection/construct +
        // 4 peephole + 2 inliner + 1 pattern-branch + 2 long-jump + 1 static
        // call = 46 removed, plus the 3 caught variants = 49 disappearing.
        let const_ops: Vec<&str> = [
            "ADD_CONST", "SUB_CONST", "MUL_CONST", "DIV_CONST", "REM_CONST",
            "POW_CONST", "BITAND_CONST", "BITOR_CONST", "BITXOR_CONST",
            "SHL_CONST", "SHR_CONST", "EQ_CONST", "NOT_EQ_CONST", "LT_CONST",
            "LT_EQ_CONST", "GT_CONST", "GT_EQ_CONST", "IN_CONST",
        ]
        .into_iter()
        .collect();
        assert_eq!(const_ops.len(), 18);
        for name in const_ops {
            assert_eq!(
                legacy_disposition_by_name(name).expect(name).disposition,
                LegacyDisposition::Removed
            );
        }
    }
}