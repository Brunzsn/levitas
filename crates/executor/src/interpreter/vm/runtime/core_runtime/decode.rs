//! Core bytecode instruction decoder for the runtime dispatch loop.

use super::*;

/// One decoded semantic core instruction (WIDE prefixes folded into operands).
pub(in crate::interpreter) struct CoreInst {
    pub start: usize,
    pub next_ip: usize,
    pub op: CoreOp,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    /// Resolved absolute target word index for control-flow ops. Compact
    /// encodings are resolved relative to the opcode word per core encoding.
    pub jump_target: Option<usize>,
}

/// Decode one instruction at `start` with WIDE prefixes, relaxed jump
/// targets, and signed compact jump deltas resolved to absolute word offsets.
pub(in crate::interpreter) fn decode_core_instruction(
    code: &[u32],
    start: usize,
    line: usize,
) -> IResult<CoreInst> {
    let mut ip = start;
    let mut overrides: [Option<u32>; 4] = [None; 4];
    let (opcode_word, compact_word, opcode) = loop {
        let Some(&word) = code.get(ip) else {
            return Err(err_kind(line, "value", "internal error: bytecode overrun"));
        };
        let op_byte = word_opcode(word);
        if op_byte == WIDE_OPCODE {
            let slot = wide_slot(word);
            if slot >= 4 {
                return Err(err_kind(line, "value", "internal error: invalid wide slot"));
            }
            if ip + 1 >= code.len() {
                return Err(err_kind(line, "value", "internal error: truncated wide operand"));
            }
            if wide_reserved_bits(word) != 0 {
                return Err(err_kind(line, "value", "internal error: malformed wide prefix"));
            }
            if overrides[slot as usize].is_some() {
                return Err(err_kind(line, "value", "internal error: duplicate wide operand"));
            }
            overrides[slot as usize] = Some(code[ip + 1]);
            ip += 2;
            continue;
        }
        let Some(op) = CoreOp::from_opcode(op_byte) else {
            return Err(err_kind(line, "value", "internal error: unknown core opcode"));
        };
        if op == CoreOp::Wide {
            return Err(err_kind(line, "value", "internal error: unexpected WIDE opcode"));
        }
        break (ip, word, op_byte);
    };
    let op = CoreOp::from_opcode(opcode).expect("checked above");
    let a = overrides[0].unwrap_or_else(|| word_a(compact_word));
    let b = overrides[1].unwrap_or_else(|| word_b(compact_word));
    let c = overrides[2].unwrap_or_else(|| word_c(compact_word));
    let next_ip = opcode_word + 1;
    let jump_target = if is_jump_core(op) {
        let target = if let Some(absolute) = overrides[3] {
            absolute as i64
        } else if matches!(op, CoreOp::JumpIfFalse | CoreOp::JumpIfBound) {
            opcode_word as i64 + sign_extend_16(compact_word >> 16) as i64
        } else {
            opcode_word as i64 + sign_extend_24(compact_word >> 8) as i64
        };
        if target < 0 || target > code.len() as i64 {
            return Err(err_kind(line, "value", "internal error: invalid jump target"));
        }
        Some(target as usize)
    } else {
        None
    };
    Ok(CoreInst {
        start,
        next_ip,
        op,
        a,
        b,
        c,
        jump_target,
    })
}

#[inline]
pub(in crate::interpreter) fn is_jump_core(op: CoreOp) -> bool {
    matches!(
        op,
        CoreOp::Jump | CoreOp::JumpIfFalse | CoreOp::JumpIfBound | CoreOp::LoopJump
    )
}
