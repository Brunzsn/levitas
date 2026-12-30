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

// legacy opcode disposition lives in its own migration module
pub use crate::legacy_isa::*;

#[cfg(test)]
mod tests;
