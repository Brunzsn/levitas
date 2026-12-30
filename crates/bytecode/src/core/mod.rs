//! Core bytecode representation, encoder, decoder, verifier, and disassembler
//! for the 73-op core ISA (IR.md "Encoding and proto" / "Core bytecode ISA").
//!
//! The core ISA has a single fixed-width 32-bit word format:
//!
//! ```text
//!  31                         8 7         0
//! +-----------------------------+----------+
//! |  C  |  B  |  A  |  opcode   |  bits    |
//! +-----------------------------+----------+
//! ```
//!
//! * The low byte is always the opcode (0 = `WIDE`, 1..=72 semantic ops).
//! * `A`, `B`, and `C` are compact 8-bit operand fields in the instruction
//!   word. Unused slots must be zero.
//! * A `WIDE` prefix (`opcode = 0`, bits 8..16 = slot 0..=3) is immediately
//!   followed by one raw 32-bit operand word. Multiple prefixes may precede
//!   one instruction; encoding emits slots in ascending order (A=0, B=1, C=2,
//!   jump target=3), and verifier enforces that canonical layout. A raw
//!   operand word overrides the corresponding compact byte, which must be zero
//!   in canonical code. A/B/C raw words are only emitted for values > 255.
//! * Jumps have no separate absolute opcodes. `JUMP`/`LOOP_JUMP` compactly
//!   encode a signed 24-bit relative delta in bits 8..32; `JUMP_IF_FALSE` and
//!   `JUMP_IF_BOUND` encode their A operand in bits 8..16 and a signed 16-bit
//!   relative delta in bits 16..32. When a delta does not fit, or the target
//!   is encoded wide, a `WIDE` slot-3 prefix carries the absolute target word
//!   index (the first word of the target instruction's encoding).
//! * Compact relative deltas are measured from the index of the jump's opcode
//!   word (not its prefix start): `target = opcode_word + delta`. Wide slot-3
//!   targets are absolute instruction-start word indices.
//! * Every word of an encoded instruction (including its `WIDE` prefixes and
//!   raw operand words) has the source line of that instruction in the direct
//!   per-word `lines` table.
//! * All label-like metadata in [`CoreProto`] (jump targets, handler targets,
//!   finally targets, loop `done` targets, await/resume points, exception and
//!   inline ranges) is resolved to word offsets. Instruction targets always
//!   point at the first word of the target instruction's encoding (its first
//!   `WIDE` prefix, if the target has prefixes).
//!
//! The encoder consumes verified LIR (`LFunction`) and produces a `CoreProto`
//! that the core runtime executes directly.
//!
//! # Runtime descriptor-mode assumptions
//!
//! The committed lowering emits descriptor-specialized forms that the runtime
//! step must implement:
//!
//! * `CONSTRUCT` uses `constructs[b]`:
//!   * `CheckHead` validates the head operand and has no destination; the
//!     encoded A field is the canonical zero placeholder.
//!   * `PrepareHead` writes the resolved head to A and the "variant selected"
//!     boolean to `variant_selected`; the expected `name` is in the descriptor.
//!   * `Construct` writes the new record/enum value to A and uses the
//!     `Value` or `Dotted` head mode plus ordered fields in the descriptor.
//! * `FOR_PREPARE` uses `for_descs[b]` and a 4-register loop block at A:
//!   * `PrepareIter` snapshots the iterable already moved into base A.
//!   * `PrepareRange` validates/initializes range state from the three
//!     `CoreValue` operands in the descriptor.
//!   * `ValidateEnumerate` validates the source in the descriptor without
//!     allocating; A is unused/ignored by runtime (lowering encodes the zero
//!     placeholder and the verifier only bounds it as a register base).
//! * `FOR_NEXT` uses `for_descs[b]`: `IterNext` or `RangeNext` writes the
//!   next item into `item`, performs the optional cleanup watermark
//!   `clear`, and branches to `done` (a word ip) when exhausted. Range loop
//!   state lives in the frame loop-state slot; the descriptor's `next_state`
//!   field is retained SSA carrier metadata and is not written per iteration.
//!   `backedge_safepoint` selects the loop cancellation safepoint behavior.
//! * `CALL` / `METHOD_CALL` descriptors hold fully evaluated register or
//!   constant `CoreValue` operands; constant values refer to
//!   `CoreProto::constants`. `MethodCall` may carry a `Place` receiver for
//!   in-place COW mutation and an optional resolved export slot.
//! * `BIND_PATTERN` / `TEST_PATTERN` pattern descriptors carry resolved
//!   binding targets (`CoreBindingTarget`) and may contain nested variant
//!   patterns with a resolved head value.
//! * `BIND_CAUGHT` binds the frame's caught error through the unified
//!   `binding_targets[a]` descriptor (register/local, global, or import).
//! * `ASSIGN_PLACE` descriptors carry a place root plus index/attr segments
//!   and an optional compound `BinaryOp`.
//! * `AWAIT` metadata (`CoreProto::awaits`) points at the AWAIT instruction
//!   start and resume instruction start, records live spill slots (sorted,
//!   unique frame registers) and the optional try error handler.
//! * Exception handlers map word ranges `[start, end)` to a handler word ip;
//!   `try_states` records the synthetic handler trampoline (`BIND_CAUGHT`)
//!   and landing block. `finally_descs` carries symbolic finally dispatch
//!   metadata even though committed SSA lowering currently expands finally
//!   into explicit CFG clones.
//!
//! `SharedCoreProto` is the plain-data, `Send` mirror used to share compiled
//! code across isolate threads. Constants reuse the existing
//! [`SharedConstant`](crate::SharedConstant) mirror
//! (aliased as `CoreConstant`): each isolate rebuilds local `Rc`-based
//! `Value` constants from it on its own thread.

pub mod decode;
pub mod disasm;
pub mod encode;
pub mod proto;
pub mod verify;

#[cfg(test)]
mod tests;

pub use decode::{
    decode_all, DecodeError, DecodeIter, DecodedInst, DecodedJump, JumpEncoding, WideOperand,
};
pub use disasm::{
    disassemble, disassemble_program, disassemble_proto, opcode_totals,
};
pub use encode::{
    encode_function, encode_lir, encode_lir_functions, EncodeError,
};
pub use proto::*;
pub use verify::{verify_proto, VerifyError};

use super::core_isa::{CoreOp, OperandKind, OperandSlot};

/// Opcode byte of the `WIDE` encoding escape prefix.
pub const WIDE_OPCODE: u8 = CoreOp::Wide.opcode();
/// Mask selecting the opcode byte of an encoded word.
pub const OPCODE_MASK: u32 = 0xFF;
/// Mask selecting a compact operand byte.
pub const COMPACT_OPERAND_MASK: u32 = 0xFF;
/// Shift of the compact A operand field.
pub const OPERAND_A_SHIFT: u32 = 8;
/// Shift of the compact B operand field.
pub const OPERAND_B_SHIFT: u32 = 16;
/// Shift of the compact C operand field.
pub const OPERAND_C_SHIFT: u32 = 24;
/// Mask selecting the compact A operand field.
pub const OPERAND_A_MASK: u32 = 0xFF << OPERAND_A_SHIFT;
/// Mask selecting the compact B operand field.
pub const OPERAND_B_MASK: u32 = 0xFF << OPERAND_B_SHIFT;
/// Mask selecting the compact C operand field.
pub const OPERAND_C_MASK: u32 = 0xFF << OPERAND_C_SHIFT;
/// Largest operand value representable in a compact field.
pub const MAX_COMPACT_OPERAND: u32 = 0xFF;
/// Top bit flag marking a constant-pool operand in a WIDE raw operand word.
pub const CONST_OPERAND_FLAG: u32 = 0x8000_0000;
/// High bit marking a constant-pool operand in a compact byte field.
pub const COMPACT_CONST_FLAG: u32 = 0x80;
/// Largest compact register index for an operand that accepts constants.
pub const COMPACT_RK_REGISTER_MAX: u32 = 0x7F;

/// Whether a canonical operand value encodes a constant-pool index.
#[inline]
pub const fn operand_is_const(value: u32) -> bool {
    value & CONST_OPERAND_FLAG != 0
}

/// Constant-pool index carried by a canonical constant operand.
#[inline]
pub const fn operand_const_index(value: u32) -> u32 {
    value & !CONST_OPERAND_FLAG
}
/// Shift of the slot byte in a `WIDE` prefix word.
pub const WIDE_SLOT_SHIFT: u32 = 8;
/// Reserved bits of a `WIDE` prefix word (must be zero).
pub const WIDE_RESERVED_MASK: u32 = 0xFFFF_0000;
/// `WIDE` slot selector for operand A.
pub const WIDE_SLOT_A: u8 = 0;
/// `WIDE` slot selector for operand B.
pub const WIDE_SLOT_B: u8 = 1;
/// `WIDE` slot selector for operand C.
pub const WIDE_SLOT_C: u8 = 2;
/// `WIDE` slot selector for the relaxed absolute jump target.
pub const WIDE_SLOT_JUMP: u8 = 3;
/// Number of valid `WIDE` slot selectors (0..=3).
pub const WIDE_SLOT_COUNT: u8 = 4;
/// Shift of the signed 24-bit relative jump delta in a compact word.
pub const JUMP24_SHIFT: u32 = 8;
/// Mask of the signed 24-bit relative jump delta.
pub const JUMP24_MASK: u32 = 0x00FF_FFFF;
/// Minimum signed 24-bit relative jump delta.
pub const JUMP24_MIN: i32 = -(1 << 23);
/// Maximum signed 24-bit relative jump delta.
pub const JUMP24_MAX: i32 = (1 << 23) - 1;
/// Shift of the signed 16-bit conditional relative jump delta.
pub const JUMP16_SHIFT: u32 = 16;
/// Mask of the signed 16-bit conditional relative jump delta.
pub const JUMP16_MASK: u32 = 0xFFFF;
/// Minimum signed 16-bit conditional relative jump delta.
pub const JUMP16_MIN: i32 = i16::MIN as i32;
/// Maximum signed 16-bit conditional relative jump delta.
pub const JUMP16_MAX: i32 = i16::MAX as i32;

/// Opcode byte stored in a 32-bit instruction word.
#[inline]
pub const fn word_opcode(word: u32) -> u8 {
    (word & OPCODE_MASK) as u8
}

/// Compact A operand byte stored in a 32-bit word.
#[inline]
pub const fn word_a(word: u32) -> u32 {
    (word >> OPERAND_A_SHIFT) & COMPACT_OPERAND_MASK
}

/// Compact B operand byte stored in a 32-bit word.
#[inline]
pub const fn word_b(word: u32) -> u32 {
    (word >> OPERAND_B_SHIFT) & COMPACT_OPERAND_MASK
}

/// Compact C operand byte stored in a 32-bit word.
#[inline]
pub const fn word_c(word: u32) -> u32 {
    (word >> OPERAND_C_SHIFT) & COMPACT_OPERAND_MASK
}

/// Slot selector of a `WIDE` prefix word.
#[inline]
pub const fn wide_slot(word: u32) -> u8 {
    ((word >> WIDE_SLOT_SHIFT) & 0xFF) as u8
}

/// Non-zero when a `WIDE` prefix word has reserved bits set.
#[inline]
pub const fn wide_reserved_bits(word: u32) -> u32 {
    word & WIDE_RESERVED_MASK
}

/// Encode a compact instruction word (caller handles `WIDE` overrides).
#[inline]
pub const fn compact_instruction_word(op: CoreOp, a: u32, b: u32, c: u32) -> u32 {
    (op.opcode() as u32)
        | ((a & COMPACT_OPERAND_MASK) << OPERAND_A_SHIFT)
        | ((b & COMPACT_OPERAND_MASK) << OPERAND_B_SHIFT)
        | ((c & COMPACT_OPERAND_MASK) << OPERAND_C_SHIFT)
}

/// Encode a `WIDE` prefix word for `slot` (0=A, 1=B, 2=C, 3=JumpTarget).
#[inline]
pub const fn wide_prefix_word(slot: u8) -> u32 {
    ((slot as u32) & 0xFF) << WIDE_SLOT_SHIFT
}

/// Encode a compact `JUMP`/`LOOP_JUMP` word with a signed 24-bit delta.
#[inline]
pub const fn jump24_word(op: CoreOp, delta: i32) -> u32 {
    (op.opcode() as u32) | (((delta as u32) & JUMP24_MASK) << JUMP24_SHIFT)
}

/// Encode a compact conditional branch word with A operand and signed 16-bit delta.
#[inline]
pub const fn conditional_jump_word(op: CoreOp, operand_a: u32, delta: i32) -> u32 {
    (op.opcode() as u32)
        | ((operand_a & COMPACT_OPERAND_MASK) << OPERAND_A_SHIFT)
        | (((delta as u32) & JUMP16_MASK) << JUMP16_SHIFT)
}

/// Sign-extend the low 16 bits of `raw`.
#[inline]
pub const fn sign_extend_16(raw: u32) -> i32 {
    let value = raw & JUMP16_MASK;
    if value & 0x8000 != 0 {
        (value | 0xFFFF_0000) as i32
    } else {
        value as i32
    }
}

/// Sign-extend the low 24 bits of `raw`.
#[inline]
pub const fn sign_extend_24(raw: u32) -> i32 {
    let value = raw & JUMP24_MASK;
    if value & 0x0080_0000 != 0 {
        (value | 0xFF00_0000) as i32
    } else {
        value as i32
    }
}

/// Whether `op` is one of the four core control-flow jump operations.
#[inline]
pub const fn is_jump_op(op: CoreOp) -> bool {
    matches!(
        op,
        CoreOp::Jump | CoreOp::LoopJump | CoreOp::JumpIfFalse | CoreOp::JumpIfBound
    )
}

/// Whether `op` is a conditional branch with an A operand and 16-bit delta.
#[inline]
pub const fn is_conditional_jump_op(op: CoreOp) -> bool {
    matches!(op, CoreOp::JumpIfFalse | CoreOp::JumpIfBound)
}

/// Compact operand slot `A`/`B`/`C`, or `None` for `Extra`/`JumpTarget`.
#[inline]
pub const fn operand_slot_index(slot: OperandSlot) -> Option<u8> {
    match slot {
        OperandSlot::A => Some(WIDE_SLOT_A),
        OperandSlot::B => Some(WIDE_SLOT_B),
        OperandSlot::C => Some(WIDE_SLOT_C),
        OperandSlot::Extra => None,
    }
}

/// Expected operand kind for `slot` on `op`, including the committed lowering
/// extension where `FOR_PREPARE` carries a `ForDesc` in slot B even though
/// the core schema lists only its base operand.
pub fn operand_kind(op: CoreOp, slot: OperandSlot) -> Option<OperandKind> {
    if let Some(desc) = op.meta().operands.iter().find(|desc| desc.slot == slot) {
        return Some(desc.kind);
    }
    if op == CoreOp::ForPrepare && slot == OperandSlot::B {
        return Some(OperandKind::ForDesc);
    }
    None
}

/// Whether `op` has a compact operand in `slot`.
pub fn has_operand(op: CoreOp, slot: OperandSlot) -> bool {
    operand_kind(op, slot).is_some()
}

/// Convert a compact byte operand into canonical form: on RK operand slots,
/// a set high bit means a small constant index and becomes
/// [`CONST_OPERAND_FLAG`] plus the index.
#[inline]
pub fn canonical_compact_operand(op: CoreOp, slot: OperandSlot, value: u32) -> u32 {
    if matches!(operand_kind(op, slot), Some(OperandKind::RegisterOrConst))
        && value & COMPACT_CONST_FLAG != 0
    {
        CONST_OPERAND_FLAG | (value & 0x7F)
    } else {
        value
    }
}

/// Compact operand slot order used for WIDE prefix emission and verification.
pub const OPERAND_SLOTS: [(OperandSlot, u8); 3] = [
    (OperandSlot::A, WIDE_SLOT_A),
    (OperandSlot::B, WIDE_SLOT_B),
    (OperandSlot::C, WIDE_SLOT_C),
];
