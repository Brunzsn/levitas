//! Fast-path execution for the core register VM.
//!
//! Executes simple non-WIDE core instructions directly on the current
//! frame's register slice without the generic decode/error/line machinery.
//! Any unsupported, wide, erroring, or effectful case returns `false`
//! without mutating state so the caller delegates to `vm_core_step` for
//! exact diagnostics and semantics.

use super::*;
use crate::interpreter::vm::bytecode::core::{
    sign_extend_16, sign_extend_24, word_a, word_b, word_c, word_opcode, CoreForDesc,
    CoreMethodReceiver, CoreSlotRef, CoreValue,
};
use crate::interpreter::vm::bytecode::core_isa::CoreOp;
use levitas_core::ops::MethodId;
use levitas_core::Number;

/// Direct numeric/comparison fast path mirroring the success cases of
/// `apply_binary`. Returns `None` for anything fallible or non-numeric so
/// the caller delegates with the original line and diagnostics.
#[inline(always)]
pub(in crate::interpreter) fn fast_binary_value(
    op: CoreOp,
    l: &Value,
    r: &Value,
) -> Option<Value> {
    match op {
        CoreOp::Eq => Some(Value::Bool(l == r)),
        CoreOp::NotEq => Some(Value::Bool(l != r)),
        CoreOp::In => None,
        CoreOp::Add
        | CoreOp::Sub
        | CoreOp::Mul
        | CoreOp::Div
        | CoreOp::Rem
        | CoreOp::Pow
        | CoreOp::BitAnd
        | CoreOp::BitOr
        | CoreOp::BitXor
        | CoreOp::Shl
        | CoreOp::Shr
        | CoreOp::Lt
        | CoreOp::LtEq
        | CoreOp::Gt
        | CoreOp::GtEq => {
            let (Value::Number(x), Value::Number(y)) = (l, r) else {
                return None;
            };
            match (*x, *y) {
                (Number::Int(a), Number::Int(b)) => match op {
                    CoreOp::Add => a.checked_add(b).map(Value::int),
                    CoreOp::Sub => a.checked_sub(b).map(Value::int),
                    CoreOp::Mul => a.checked_mul(b).map(Value::int),
                    CoreOp::Div => {
                        if b == 0 {
                            None
                        } else {
                            Some(Value::float(a as f64 / b as f64))
                        }
                    }
                    CoreOp::Rem => {
                        if b == 0 {
                            None
                        } else if a == i64::MIN && b == -1 {
                            Some(Value::int(0))
                        } else {
                            Some(Value::int(a % b))
                        }
                    }
                    CoreOp::Pow => {
                        if b >= 0 && b <= u32::MAX as i64 {
                            a.checked_pow(b as u32).map(Value::int)
                        } else {
                            None
                        }
                    }
                    CoreOp::BitAnd => Some(Value::int(a & b)),
                    CoreOp::BitOr => Some(Value::int(a | b)),
                    CoreOp::BitXor => Some(Value::int(a ^ b)),
                    CoreOp::Shl => {
                        if (0..64).contains(&b) {
                            Some(Value::int(a.wrapping_shl(b as u32)))
                        } else {
                            None
                        }
                    }
                    CoreOp::Shr => {
                        if (0..64).contains(&b) {
                            Some(Value::int(a.wrapping_shr(b as u32)))
                        } else {
                            None
                        }
                    }
                    CoreOp::Lt => Some(Value::Bool(a < b)),
                    CoreOp::LtEq => Some(Value::Bool(a <= b)),
                    CoreOp::Gt => Some(Value::Bool(a > b)),
                    _ => Some(Value::Bool(a >= b)),
                },
                _ => match op {
                    CoreOp::Add => Some(Value::float(x.as_f64() + y.as_f64())),
                    CoreOp::Sub => Some(Value::float(x.as_f64() - y.as_f64())),
                    CoreOp::Mul => Some(Value::float(x.as_f64() * y.as_f64())),
                    CoreOp::Div => {
                        let d = y.as_f64();
                        if d == 0.0 {
                            None
                        } else {
                            Some(Value::float(x.as_f64() / d))
                        }
                    }
                    CoreOp::Rem => {
                        let d = y.as_f64();
                        if d == 0.0 {
                            None
                        } else {
                            Some(Value::float(x.as_f64() % d))
                        }
                    }
                    _ => None,
                },
            }
        }
        _ => None,
    }
}

/// Direct numeric/unary fast path mirroring `apply_unary`.
/// Resolve one non-WIDE RK operand byte on a binary instruction: high bit
/// set means a small constant index, otherwise a compact register (<128).
#[inline(always)]
fn fast_compact_rk_ref<'a>(
    regs: &'a [Option<Value>],
    proto: &'a CoreProto,
    raw: u32,
) -> Option<&'a Value> {
    if raw & 0x80 != 0 {
        proto.constants.get((raw & 0x7F) as usize)
    } else {
        regs.get(raw as usize).and_then(|v| v.as_ref())
    }
}

#[inline(always)]
fn fast_length(v: &Value) -> Option<i64> {
    match v {
        Value::List(items) => Some(items.len() as i64),
        Value::Map(pairs) => Some(pairs.len() as i64),
        Value::Str(s) => Some(s.char_len() as i64),
        Value::Bytes(data) => Some(data.len() as i64),
        _ => None,
    }
}

#[inline(always)]
fn fast_index_int(base: &Value, i: i64) -> Option<Value> {
    match base {
        Value::List(items) => {
            let len = items.len() as i64;
            let idx = if i < 0 { i + len } else { i };
            if idx < 0 || idx as usize >= items.len() {
                return None;
            }
            Some(items[idx as usize].clone())
        }
        Value::Str(s) if s.is_ascii() => {
            let len = s.byte_len() as i64;
            let idx = if i < 0 { i + len } else { i };
            if idx < 0 || idx as usize >= len as usize {
                return None;
            }
            Some(Value::char_str(s.as_bytes()[idx as usize] as char))
        }
        Value::Bytes(data) => {
            let len = data.len() as i64;
            let idx = if i < 0 { i + len } else { i };
            if idx < 0 || idx as usize >= data.len() {
                return None;
            }
            Some(Value::int(i64::from(data[idx as usize])))
        }
        _ => None,
    }
}

#[inline(always)]
pub(in crate::interpreter) fn fast_unary_value(op: CoreOp, v: &Value) -> Option<Value> {
    match op {
        CoreOp::UnaryNeg => match v {
            Value::Number(Number::Int(i)) => i.checked_neg().map(Value::int),
            Value::Number(Number::Float(f)) => Some(Value::float(-f)),
            _ => None,
        },
        CoreOp::UnaryNot => Some(Value::Bool(!v.truthy())),
        CoreOp::UnaryBitNot => match v {
            Value::Number(n) => n.to_i64().map(|i| Value::int(!i)),
            _ => None,
        },
        _ => None,
    }
}

/// Execute one non-WIDE core instruction directly on the active frame.
/// Returns `true` only when it completed with the same state/ip changes as
/// `vm_core_step`; on `false` nothing was mutated and the caller runs the
/// generic step.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(in crate::interpreter) fn try_core_fast_step(
    proto: &CoreProto,
    word: u32,
    regs: &mut [Option<Value>],
    loop_states: &mut [Option<LoopState>],
    captures: &Captures,
    bound_params: &[bool],
    global_slots: &mut [Option<Value>],
    safepoint_inactive: bool,
    sweep_armed: bool,
    ip: &mut usize,
) -> bool {
    let start_ip = *ip;
    let opcode = word_opcode(word);
    let Some(op) = CoreOp::from_opcode(opcode) else {
        return false;
    };
    if op == CoreOp::Wide {
        return false;
    }
    let a = word_a(word);
    let b = word_b(word);
    let c = word_c(word);
    let next = start_ip + 1;
    match op {
        CoreOp::LoadConst => {
            let (Some(word_const), true) = (
                proto.constants.get(b as usize),
                (a as usize) < regs.len(),
            ) else {
                return false;
            };
            regs[a as usize] = Some(word_const.clone());
            *ip = next;
            true
        }
        CoreOp::LoadNone | CoreOp::LoadTrue | CoreOp::LoadFalse => {
            if a as usize >= regs.len() {
                return false;
            }
            let value = match op {
                CoreOp::LoadNone => Value::None,
                CoreOp::LoadTrue => Value::Bool(true),
                _ => Value::Bool(false),
            };
            regs[a as usize] = Some(value);
            *ip = next;
            true
        }
        CoreOp::LoadLocal => {
            let (a, b) = (a as usize, b as usize);
            if a >= regs.len() || b >= regs.len() {
                return false;
            }
            let Some(value) = regs[b].clone() else {
                return false;
            };
            regs[a] = Some(value);
            *ip = next;
            true
        }
        CoreOp::StoreLocal => {
            let (a, b) = (a as usize, b as usize);
            if a >= regs.len() || b >= regs.len() {
                return false;
            }
            if a == b {
                *ip = next;
                return true;
            }
            let value = regs[b].clone();
            regs[a] = value;
            *ip = next;
            true
        }
        CoreOp::MoveReg => {
            let (a, b) = (a as usize, b as usize);
            if a >= regs.len() || b >= regs.len() {
                return false;
            }
            let value = core_take_temp_slot(&mut regs[b]);
            regs[a] = value;
            *ip = next;
            true
        }
        CoreOp::LoadCapture => {
            let idx = b as usize;
            let (a, idx) = (a as usize, idx);
            if a >= regs.len() {
                return false;
            }
            let Some(value) = captures.get(idx).and_then(|s| s.as_ref()).cloned() else {
                return false;
            };
            regs[a] = Some(value);
            *ip = next;
            true
        }
        CoreOp::LoadGlobal => {
            let (a, slot) = (a as usize, b as usize);
            if a >= regs.len() || slot >= global_slots.len() {
                return false;
            }
            let Some(value) = global_slots[slot].clone() else {
                return false;
            };
            regs[a] = Some(value);
            *ip = next;
            true
        }
        CoreOp::StoreGlobal => {
            let (slot, b) = (a as usize, b as usize);
            if slot >= global_slots.len() || b >= regs.len() {
                return false;
            }
            let value = core_take_temp_slot(&mut regs[b]);
            global_slots[slot] = value;
            *ip = next;
            true
        }
        CoreOp::ClearTemps => {
            if sweep_armed {
                return false;
            }
            let base = a as usize;
            let end = if b == 0 {
                regs.len()
            } else {
                (b as usize).min(regs.len())
            };
            if base > end {
                return false;
            }
            for slot in &mut regs[base..end] {
                if slot.is_some() {
                    *slot = None;
                }
            }
            *ip = next;
            true
        }
        CoreOp::UnaryNeg | CoreOp::UnaryNot | CoreOp::UnaryBitNot => {
            let (a, b) = (a as usize, b as usize);
            if a >= regs.len() || b >= regs.len() {
                return false;
            }
            let Some(value) = regs[b].as_ref() else {
                return false;
            };
            let Some(out) = fast_unary_value(op, value) else {
                return false;
            };
            regs[a] = Some(out);
            *ip = next;
            true
        }
        CoreOp::Add
        | CoreOp::Sub
        | CoreOp::Mul
        | CoreOp::Div
        | CoreOp::Rem
        | CoreOp::Pow
        | CoreOp::BitAnd
        | CoreOp::BitOr
        | CoreOp::BitXor
        | CoreOp::Shl
        | CoreOp::Shr
        | CoreOp::Eq
        | CoreOp::NotEq
        | CoreOp::Lt
        | CoreOp::LtEq
        | CoreOp::Gt
        | CoreOp::GtEq => {
            let a = a as usize;
            if a >= regs.len() {
                return false;
            }
            let (Some(l), Some(r)) = (
                fast_compact_rk_ref(regs, proto, b),
                fast_compact_rk_ref(regs, proto, c),
            ) else {
                return false;
            };
            let Some(out) = fast_binary_value(op, l, r) else {
                return false;
            };
            let branch_truthy = out.truthy();
            regs[a] = Some(out);
            // Fuse an immediately following JUMP_IF_FALSE on the comparison
            // result into this dispatch step (no new opcode; the result
            // register is still written so later uses stay exact).
            if matches!(
                op,
                CoreOp::Eq
                    | CoreOp::NotEq
                    | CoreOp::Lt
                    | CoreOp::LtEq
                    | CoreOp::Gt
                    | CoreOp::GtEq
            ) {
                if let Some(&next_word) = proto.code.get(next) {
                    if word_opcode(next_word) == CoreOp::JumpIfFalse.opcode()
                        && word_a(next_word) == a as u32
                    {
                        let delta = sign_extend_16(next_word >> 16);
                        let target = next as i64 + delta as i64;
                        if target >= 0 && target as usize <= proto.code.len() {
                            *ip = if branch_truthy {
                                next + 1
                            } else {
                                target as usize
                            };
                            return true;
                        }
                    }
                }
            }
            *ip = next;
            true
        }
        CoreOp::Truthy => {
            let (a, b) = (a as usize, b as usize);
            if a >= regs.len() || b >= regs.len() {
                return false;
            }
            let Some(value) = regs[b].as_ref() else {
                return false;
            };
            let out = value.truthy();
            regs[a] = Some(Value::Bool(out));
            *ip = next;
            true
        }
        CoreOp::Jump => {
            let delta = sign_extend_24(word >> 8);
            let target = start_ip as i64 + delta as i64;
            if target < 0 || target as usize > proto.code.len() {
                return false;
            }
            *ip = target as usize;
            true
        }
        CoreOp::LoopJump => {
            if !safepoint_inactive || sweep_armed {
                return false;
            }
            let delta = sign_extend_24(word >> 8);
            let target = start_ip as i64 + delta as i64;
            if target < 0 || target as usize > proto.code.len() {
                return false;
            }
            let target = target as usize;
            // Fuse a loop back-edge into a target FOR_NEXT dispatch step:
            // same instruction stream, one fewer dispatch per iteration.
            if let Some(&target_word) = proto.code.get(target) {
                if word_opcode(target_word) == CoreOp::ForNext.opcode() {
                    let mut fused_ip = target;
                    if !try_core_fast_step(
                        proto,
                        target_word,
                        regs,
                        loop_states,
                        captures,
                        bound_params,
                        global_slots,
                        safepoint_inactive,
                        sweep_armed,
                        &mut fused_ip,
                    ) {
                        return false;
                    }
                    *ip = fused_ip;
                    return true;
                }
            }
            *ip = target;
            true
        }
        CoreOp::JumpIfFalse => {
            let a = a as usize;
            if a >= regs.len() {
                return false;
            }
            let Some(cond) = regs[a].as_ref() else {
                return false;
            };
            if !cond.truthy() {
                let delta = sign_extend_16(word >> 16);
                let target = start_ip as i64 + delta as i64;
                if target < 0 || target as usize > proto.code.len() {
                    return false;
                }
                *ip = target as usize;
            } else {
                *ip = next;
            }
            true
        }
        CoreOp::JumpIfBound => {
            let idx = a as usize;
            let bound = bound_params.get(idx).copied();
            match bound {
                Some(true) => {
                    let delta = sign_extend_16(word >> 16);
                    let target = start_ip as i64 + delta as i64;
                    if target < 0 || target as usize > proto.code.len() {
                        return false;
                    }
                    *ip = target as usize;
                }
                Some(false) => *ip = next,
                None => return false,
            }
            true
        }
        CoreOp::ForNext => {
            let base = a as usize;
            let Some(desc) = proto.for_descs.get(b as usize) else {
                return false;
            };
            match desc {
                CoreForDesc::RangeNext {
                    item,
                    next_state,
                    done,
                    backedge_safepoint,
                    clear,
                } => {
                    if *backedge_safepoint && !safepoint_inactive {
                        return false;
                    }
                    if clear.is_some() {
                        return false;
                    }
                    let (item, next_state, done) =
                        (*item as usize, *next_state as usize, *done as usize);
                    if item >= regs.len()
                        || next_state >= regs.len()
                        || done > proto.code.len()
                        || base >= loop_states.len()
                    {
                        return false;
                    }
                    match loop_states[base] {
                        Some(LoopState::Range {
                            cur,
                            step,
                            remaining,
                        }) if remaining > 0 => {
                            regs[item] = Some(Value::int(cur));
                            regs[next_state] = Some(Value::None);
                            let next_remaining = remaining - 1;
                            loop_states[base] = Some(LoopState::Range {
                                cur: if next_remaining > 0 {
                                    cur.wrapping_add(step)
                                } else {
                                    cur
                                },
                                step,
                                remaining: next_remaining,
                            });
                            *ip = next;
                        }
                        _ => {
                            if item >= proto.local_count as usize {
                                regs[item] = Some(Value::None);
                            }
                            *ip = done;
                        }
                    }
                    true
                }
                CoreForDesc::IterNext {
                    item,
                    done,
                    backedge_safepoint,
                    clear,
                } => {
                    if *backedge_safepoint && !safepoint_inactive {
                        return false;
                    }
                    if clear.is_some() {
                        return false;
                    }
                    let (item, done) = (*item as usize, *done as usize);
                    if item >= regs.len() || done > proto.code.len() || base >= loop_states.len()
                    {
                        return false;
                    }
                    let Some(LoopState::Iter { kind, idx }) = loop_states[base] else {
                        if item >= proto.local_count as usize {
                                regs[item] = Some(Value::None);
                            }
                        *ip = done;
                        return true;
                    };
                    if matches!(kind, LoopIterKind::Host) {
                        return false;
                    }
                    let snapshot = regs.get(base + 1).and_then(|v| v.as_ref());
                    let next_item = loop_snapshot_next(snapshot, kind, idx);
                    if let Some((value, next_idx)) = next_item {
                        regs[item] = Some(value);
                        loop_states[base] = Some(LoopState::Iter {
                            kind,
                            idx: next_idx,
                        });
                        *ip = next;
                    } else {
                        if item >= proto.local_count as usize {
                                regs[item] = Some(Value::None);
                            }
                        *ip = done;
                    }
                    true
                }
                _ => false,
            }
        }
        CoreOp::GetIndex => {
            let Some(desc) = proto.index_descs.get(c as usize) else {
                return false;
            };
            let base = regs.get(b as usize).and_then(|v| v.as_ref());
            let Some(base) = base else { return false };
            let key_ref = match desc.key {
                CoreValue::Const(idx) => proto.constants.get(idx as usize),
                CoreValue::Register(reg) => {
                    regs.get(reg as usize).and_then(|v| v.as_ref())
                }
            };
            let Some(Value::Number(Number::Int(i))) = key_ref else {
                return false;
            };
            let Some(out) = fast_index_int(base, *i) else {
                return false;
            };
            let a_idx = a as usize;
            if a_idx >= regs.len() {
                return false;
            }
            regs[a_idx] = Some(out);
            *ip = next;
            true
        }
        CoreOp::MethodCall => {
            let Some(desc) = proto.methods.get(b as usize) else {
                return false;
            };
            if !desc.kwargs.is_empty() || desc.export.is_some() {
                return false;
            }
            let a_idx = a as usize;
            if a_idx >= regs.len() {
                return false;
            }
            match desc.method_id {
                MethodId::Length => {
                    if !desc.args.is_empty() {
                        return false;
                    }
                    let (len, clear_temp) = match &desc.receiver {
                        CoreMethodReceiver::Value(CoreValue::Const(idx)) => {
                            let Some(value) = proto.constants.get(*idx as usize) else {
                                return false;
                            };
                            let Some(len) = fast_length(value) else {
                                return false;
                            };
                            (len, None)
                        }
                        CoreMethodReceiver::Value(CoreValue::Register(reg)) => {
                            let reg = *reg as usize;
                            let Some(Some(value)) = regs.get(reg) else {
                                return false;
                            };
                            let Some(len) = fast_length(value) else {
                                return false;
                            };
                            (
                                len,
                                (reg >= proto.local_count as usize).then_some(reg),
                            )
                        }
                        CoreMethodReceiver::Place(place) => {
                            if !place.segments.is_empty() {
                                return false;
                            }
                            let CoreSlotRef::Local(local) = place.root else {
                                return false;
                            };
                            let Some(Some(value)) = regs.get(local as usize) else {
                                return false;
                            };
                            let Some(len) = fast_length(value) else {
                                return false;
                            };
                            (len, None)
                        }
                    };
                    if let Some(reg) = clear_temp {
                        core_release_temp_slot(&mut regs[reg]);
                    }
                    regs[a_idx] = Some(Value::int(len));
                    *ip = next;
                    true
                }
                MethodId::Append | MethodId::Push => {
                    if desc.args.len() != 1 {
                        return false;
                    }
                    let CoreMethodReceiver::Place(place) = &desc.receiver else {
                        return false;
                    };
                    if !place.segments.is_empty() {
                        return false;
                    }
                    let CoreSlotRef::Local(local) = place.root else {
                        return false;
                    };
                    let local = local as usize;
                    let arg_source = desc.args[0];
                    // Cloning the receiver local as the argument would make
                    // it shared before the in-place mutation; delegate that
                    // self-append case to COW-aware slow dispatch.
                    if let CoreValue::Register(reg) = arg_source {
                        if reg as usize == local {
                            return false;
                        }
                    }
                    let unique = matches!(
                        regs.get(local),
                        Some(Some(Value::List(rc)))
                            if Rc::strong_count(rc) == 1 && Rc::weak_count(rc) == 0
                    );
                    if !unique {
                        return false;
                    }
                    // Validate the argument exists before mutating.
                    match arg_source {
                        CoreValue::Const(idx) => {
                            if proto.constants.get(idx as usize).is_none() {
                                return false;
                            }
                        }
                        CoreValue::Register(reg) => {
                            if regs.get(reg as usize).and_then(|v| v.as_ref()).is_none() {
                                return false;
                            }
                        }
                    }
                    let arg = match arg_source {
                        CoreValue::Const(idx) => {
                            proto.constants[idx as usize].clone()
                        }
                        CoreValue::Register(reg) => {
                            let reg = reg as usize;
                            if reg >= proto.local_count as usize {
                                let Some(value) = core_take_temp_slot(&mut regs[reg]) else {
                                    return false;
                                };
                                value
                            } else {
                                let Some(value) = regs[reg].clone() else {
                                    return false;
                                };
                                value
                            }
                        }
                    };
                    let Some(Value::List(rc)) = regs[local].as_mut() else {
                        return false;
                    };
                    let items = Rc::get_mut(rc).expect("checked unique receiver");
                    items.push(arg);
                    regs[a_idx] = Some(Value::None);
                    *ip = next;
                    true
                }
                MethodId::Pop => {
                    if desc.args.len() > 1 {
                        return false;
                    }
                    let CoreMethodReceiver::Place(place) = &desc.receiver else {
                        return false;
                    };
                    if !place.segments.is_empty() {
                        return false;
                    }
                    let CoreSlotRef::Local(local) = place.root else {
                        return false;
                    };
                    let local = local as usize;
                    let len = match regs.get(local) {
                        Some(Some(Value::List(rc)))
                            if Rc::strong_count(rc) == 1 && Rc::weak_count(rc) == 0 =>
                        {
                            rc.len() as i64
                        }
                        _ => return false,
                    };
                    let arg_source = desc.args.first().copied();
                    let pop_index = match arg_source {
                        None => {
                            if len == 0 {
                                return false;
                            }
                            None
                        }
                        Some(source) => {
                            let key_ref = match source {
                                CoreValue::Const(idx) => proto.constants.get(idx as usize),
                                CoreValue::Register(reg) => {
                                    regs.get(reg as usize).and_then(|v| v.as_ref())
                                }
                            };
                            let Some(Value::Number(Number::Int(i))) = key_ref else {
                                return false;
                            };
                            let idx = if *i < 0 { *i + len } else { *i };
                            if idx < 0 || idx >= len {
                                return false;
                            }
                            Some(idx as usize)
                        }
                    };
                    // Consume a temp argument only after validation succeeds.
                    if let Some(CoreValue::Register(reg)) = arg_source {
                        let reg = reg as usize;
                        if reg >= proto.local_count as usize {
                            if core_take_temp_slot(&mut regs[reg]).is_none() {
                                return false;
                            }
                        }
                    }
                    let Some(Value::List(rc)) = regs[local].as_mut() else {
                        return false;
                    };
                    let items = Rc::get_mut(rc).expect("checked unique receiver");
                    let popped = match pop_index {
                        Some(idx) => items.remove(idx),
                        None => items.pop().expect("checked non-empty"),
                    };
                    regs[a_idx] = Some(popped);
                    *ip = next;
                    true
                }
                _ => false,
            }
        }
        CoreOp::AssignPlace => {
            let Some(desc) = proto.assigns.get(a as usize) else {
                return false;
            };
            if desc.op.is_some() || !desc.place.segments.is_empty() {
                return false;
            }
            let root = desc.place.root;
            // Validate the destination root before consuming any RHS temp.
            match root {
                CoreSlotRef::Local(slot) => {
                    if slot as usize >= regs.len() {
                        return false;
                    }
                }
                CoreSlotRef::Global(slot) => {
                    if slot as usize >= global_slots.len() {
                        return false;
                    }
                }
                _ => return false,
            }
            let rhs = match desc.value {
                CoreValue::Const(idx) => match proto.constants.get(idx as usize) {
                    Some(value) => value.clone(),
                    None => return false,
                },
                CoreValue::Register(reg) => {
                    let reg = reg as usize;
                    if reg >= regs.len() {
                        return false;
                    }
                    if reg >= proto.local_count as usize {
                        match core_take_temp_slot(&mut regs[reg]) {
                            Some(value) => value,
                            None => return false,
                        }
                    } else {
                        match regs[reg].clone() {
                            Some(value) => value,
                            None => return false,
                        }
                    }
                }
            };
            match root {
                CoreSlotRef::Local(slot) => {
                    regs[slot as usize] = Some(rhs);
                }
                CoreSlotRef::Global(slot) => {
                    global_slots[slot as usize] = Some(rhs);
                }
                _ => unreachable!(),
            }
            *ip = next;
            true
        }
        _ => false,
    }
}
