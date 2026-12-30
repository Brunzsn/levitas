//! Legacy opcode disposition table for the 73-op core ISA.
//!
//! Maps all 121 former legacy opcode bytes onto `CoreOp` or records that an
//! operation was removed and where its effect now lives (HIR/SSA lowering,
//! descriptors, or encoding selection).

use crate::core_isa::{
    CoreOp, CORE_NEW_SEMANTIC_COUNT, CORE_OPS, LEGACY_DISAPPEARED_COUNT, LEGACY_KEPT_COUNT,
    LEGACY_KEPT_SEMANTIC_COUNT, LEGACY_OPCODE_COUNT, LEGACY_REMOVED_COUNT, LEGACY_REPLACED_COUNT,
    LEGACY_SEMANTIC_OPCODE_COUNT,
};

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
