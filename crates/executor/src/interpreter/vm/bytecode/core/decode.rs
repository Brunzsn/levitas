//! Core bytecode decoder and decode iterator.

use std::fmt;

use super::{
    canonical_compact_operand, is_conditional_jump_op, is_jump_op, sign_extend_16, sign_extend_24,
    wide_reserved_bits, wide_slot, word_a, word_b, word_c, word_opcode, JUMP16_SHIFT,
    JUMP24_SHIFT, WIDE_OPCODE, WIDE_SLOT_A, WIDE_SLOT_B, WIDE_SLOT_C, WIDE_SLOT_COUNT,
    WIDE_SLOT_JUMP,
};
use crate::interpreter::vm::bytecode::core_isa::{CoreOp, OperandSlot};

/// A `WIDE` prefix operand and its raw 32-bit value word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WideOperand {
    /// Slot selector: 0=A, 1=B, 2=C, 3=JumpTarget.
    pub slot: u8,
    /// Word index of the `WIDE` prefix word.
    pub prefix_ip: u32,
    /// Raw 32-bit operand value following the prefix.
    pub value: u32,
}

/// Encoding form chosen for a jump's target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JumpEncoding {
    /// `JUMP`/`LOOP_JUMP` signed 24-bit relative delta from the opcode word.
    Relative24,
    /// `JUMP_IF_FALSE`/`JUMP_IF_BOUND` signed 16-bit relative delta from the
    /// opcode word.
    Relative16,
    /// `WIDE` slot-3 prefix carrying an absolute instruction-start word ip.
    WideAbsolute,
}

/// Decoded jump target information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DecodedJump {
    pub encoding: JumpEncoding,
    /// Resolved absolute target word index.
    pub target: u32,
    /// Signed relative delta for compact encodings; `None` for wide absolute.
    pub delta: Option<i32>,
}

/// One decoded core instruction (a `WIDE` prefix sequence plus its opcode word).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedInst {
    /// First word of the instruction's encoding (its first `WIDE` prefix, if
    /// any; otherwise the opcode word).
    pub start: u32,
    /// Word index of the opcode word.
    pub opcode_word: u32,
    /// Total number of encoded words (prefixes + raw operand words + opcode).
    pub word_count: u32,
    /// Semantic core operation (never `CoreOp::Wide`).
    pub op: CoreOp,
    /// Effective A operand (wide raw word if widened, else compact byte).
    pub a: u32,
    /// Effective B operand (wide raw word if widened, else compact byte).
    pub b: u32,
    /// Effective C operand (wide raw word if widened, else compact byte).
    pub c: u32,
    /// Raw compact operand bytes as stored in the opcode word.
    pub compact: [u8; 3],
    /// `WIDE` prefixes in encounter order.
    pub wides: Vec<WideOperand>,
    /// Jump target info for control-flow ops.
    pub jump: Option<DecodedJump>,
}

impl DecodedInst {
    /// Raw opcode word for this instruction.
    #[inline]
    pub fn raw_word(&self, code: &[u32]) -> u32 {
        code.get(self.opcode_word as usize).copied().unwrap_or(0)
    }

    /// Whether slot `slot` (0..=3) was encoded with a `WIDE` prefix.
    pub fn wide_operand(&self, slot: u8) -> Option<WideOperand> {
        self.wides.iter().copied().find(|wide| wide.slot == slot)
    }
}

/// Decoding failure for malformed core bytecode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Opcode byte outside the 73-op core ISA allowlist (0..=72).
    UnknownOpcode { ip: u32, opcode: u8 },
    /// A `WIDE` prefix has no following raw operand word.
    TruncatedWideOperand { prefix_ip: u32 },
    /// `WIDE` slot selector outside 0..=3.
    InvalidWideSlot { ip: u32, slot: u8 },
    /// Reserved bits 16..32 of a `WIDE` prefix word are non-zero.
    ReservedWideBits { ip: u32, word: u32 },
    /// The same slot has more than one `WIDE` prefix.
    DuplicateWideSlot { ip: u32, slot: u8 },
    /// A relative jump resolves to a negative or unrepresentable word target.
    InvalidJumpTarget { ip: u32, target: i64 },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOpcode { ip, opcode } => {
                write!(f, "unknown core opcode byte {opcode} at word {ip}")
            }
            Self::TruncatedWideOperand { prefix_ip } => {
                write!(f, "WIDE prefix at word {prefix_ip} has no raw operand word")
            }
            Self::InvalidWideSlot { ip, slot } => {
                write!(f, "WIDE prefix at word {ip} has invalid slot {slot}")
            }
            Self::ReservedWideBits { ip, word } => {
                write!(f, "WIDE prefix at word {ip} has reserved bits set: 0x{word:08X}")
            }
            Self::DuplicateWideSlot { ip, slot } => {
                write!(f, "duplicate WIDE prefix for slot {slot} at word {ip}")
            }
            Self::InvalidJumpTarget { ip, target } => {
                write!(f, "jump at word {ip} resolves out of range: {target}")
            }
        }
    }
}

impl std::error::Error for DecodeError {}

/// Iterator over decoded core instructions.
///
/// Yields one result per encoded instruction. On the first decoding error the
/// iterator yields the error and then ends.
pub struct DecodeIter<'a> {
    code: &'a [u32],
    ip: usize,
}

impl<'a> DecodeIter<'a> {
    /// Decode `code` starting at word 0.
    pub fn new(code: &'a [u32]) -> Self {
        Self { code, ip: 0 }
    }

    /// Decode `code` starting at word index `start`.
    pub fn starting_at(code: &'a [u32], start: usize) -> Self {
        Self { code, ip: start }
    }

    /// Current word ip of the next instruction.
    pub fn ip(&self) -> usize {
        self.ip
    }

    /// Whether all words have been consumed without error.
    pub fn is_done(&self) -> bool {
        self.ip >= self.code.len()
    }
}

impl<'a> Iterator for DecodeIter<'a> {
    type Item = Result<DecodedInst, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.ip >= self.code.len() {
            return None;
        }
        let start = self.ip;
        match decode_one(self.code, start) {
            Ok(inst) => {
                self.ip = inst.opcode_word as usize + 1;
                Some(Ok(inst))
            }
            Err(error) => {
                self.ip = self.code.len();
                Some(Err(error))
            }
        }
    }
}

/// Decode every instruction in `code`.
pub fn decode_all(code: &[u32]) -> Result<Vec<DecodedInst>, DecodeError> {
    let mut decoded = Vec::with_capacity(code.len());
    for inst in DecodeIter::new(code) {
        decoded.push(inst?);
    }
    Ok(decoded)
}

fn decode_one(code: &[u32], start: usize) -> Result<DecodedInst, DecodeError> {
    let mut ip = start;
    let mut overrides: [Option<WideOperand>; WIDE_SLOT_COUNT as usize] = [None; 4];
    let mut wides = Vec::new();
    loop {
        let Some(&word) = code.get(ip) else {
            return Err(DecodeError::TruncatedWideOperand {
                prefix_ip: start as u32,
            });
        };
        let opcode = word_opcode(word);
        if opcode == WIDE_OPCODE {
            if wide_reserved_bits(word) != 0 {
                return Err(DecodeError::ReservedWideBits {
                    ip: ip as u32,
                    word,
                });
            }
            let slot = wide_slot(word);
            if slot >= WIDE_SLOT_COUNT {
                return Err(DecodeError::InvalidWideSlot {
                    ip: ip as u32,
                    slot,
                });
            }
            let Some(&raw) = code.get(ip + 1) else {
                return Err(DecodeError::TruncatedWideOperand {
                    prefix_ip: ip as u32,
                });
            };
            if overrides[slot as usize].is_some() {
                return Err(DecodeError::DuplicateWideSlot {
                    ip: ip as u32,
                    slot,
                });
            }
            let wide = WideOperand {
                slot,
                prefix_ip: ip as u32,
                value: raw,
            };
            overrides[slot as usize] = Some(wide);
            wides.push(wide);
            ip += 2;
            continue;
        }

        let Some(op) = CoreOp::from_opcode(opcode) else {
            return Err(DecodeError::UnknownOpcode {
                ip: ip as u32,
                opcode,
            });
        };
        debug_assert_ne!(op, CoreOp::Wide);
        let opcode_word = ip;
        let compact = [
            word_a(word) as u8,
            word_b(word) as u8,
            word_c(word) as u8,
        ];
        let a = overrides[WIDE_SLOT_A as usize]
            .map(|wide| wide.value)
            .unwrap_or(compact[0] as u32);
        let b = match overrides[WIDE_SLOT_B as usize] {
            Some(wide) => wide.value,
            None => canonical_compact_operand(op, OperandSlot::B, compact[1] as u32),
        };
        let c = match overrides[WIDE_SLOT_C as usize] {
            Some(wide) => wide.value,
            None => canonical_compact_operand(op, OperandSlot::C, compact[2] as u32),
        };

        let jump = if is_jump_op(op) {
            if let Some(wide) = overrides[WIDE_SLOT_JUMP as usize] {
                Some(DecodedJump {
                    encoding: JumpEncoding::WideAbsolute,
                    target: wide.value,
                    delta: None,
                })
            } else if is_conditional_jump_op(op) {
                let delta = sign_extend_16(word >> JUMP16_SHIFT);
                let target = opcode_word as i64 + delta as i64;
                if target < 0 || target > u32::MAX as i64 {
                    return Err(DecodeError::InvalidJumpTarget {
                        ip: opcode_word as u32,
                        target,
                    });
                }
                Some(DecodedJump {
                    encoding: JumpEncoding::Relative16,
                    target: target as u32,
                    delta: Some(delta),
                })
            } else {
                let delta = sign_extend_24(word >> JUMP24_SHIFT);
                let target = opcode_word as i64 + delta as i64;
                if target < 0 || target > u32::MAX as i64 {
                    return Err(DecodeError::InvalidJumpTarget {
                        ip: opcode_word as u32,
                        target,
                    });
                }
                Some(DecodedJump {
                    encoding: JumpEncoding::Relative24,
                    target: target as u32,
                    delta: Some(delta),
                })
            }
        } else {
            None
        };

        let word_count = (opcode_word - start + 1) as u32;
        return Ok(DecodedInst {
            start: start as u32,
            opcode_word: opcode_word as u32,
            word_count,
            op,
            a,
            b,
            c,
            compact,
            wides,
            jump,
        });
    }
}
