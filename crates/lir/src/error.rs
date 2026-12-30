//! Lowering failures reported by SSA-to-LIR translation.

use crate::{LabelId, Register};
use levitas_core::ops::{BinaryOp, UnaryOp};
use levitas_ir::{BlockId, CleanupId, ConstId, Line, LocalId, NameId, PatternId, SlotRef, ValueId};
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
