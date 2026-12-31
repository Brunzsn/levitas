//! Fast-path execution for the core register VM.
//!
//! Executes simple non-WIDE core instructions directly on the current
//! frame's register slice without the generic decode/error/line machinery.
//! Any unsupported, wide, erroring, or effectful case returns `false`
//! without mutating state so the caller delegates to `vm_core_step` for
//! exact diagnostics and semantics.

use super::*;
use crate::interpreter::vm::bytecode::core::{
    sign_extend_16, sign_extend_24, word_a, word_b, word_c, word_opcode, CoreCallDesc,
    CoreConstructDesc, CoreConstructHead, CoreForDesc, CoreMethodDesc, CoreMethodReceiver, CorePattern,
    CorePlaceSegment, CoreSlotRef, CoreTypeTestDesc, CoreValue, COMPACT_CONST_FLAG,
};
use crate::interpreter::vm::bytecode::core_isa::CoreOp;
use levitas_core::ops::MethodId;
use levitas_core::value::RecordVal;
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
                    // `**` always produces a float (SPEC 5.2), even int/int.
                    CoreOp::Pow => {
                        if (0..=3).contains(&b) && a.unsigned_abs() <= 100_000 {
                            let base = a as f64;
                            Some(Value::float(match b {
                                0 => 1.0,
                                1 => base,
                                2 => base * base,
                                _ => base * base * base,
                            }))
                        } else {
                            Some(Value::float((a as f64).powf(b as f64)))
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
                    CoreOp::GtEq => Some(Value::Bool(a >= b)),
                    _ => None,
                },
                (Number::Float(a), Number::Float(b)) => match op {
                    CoreOp::Add => Some(Value::float(a + b)),
                    CoreOp::Sub => Some(Value::float(a - b)),
                    CoreOp::Mul => Some(Value::float(a * b)),
                    CoreOp::Div => {
                        if b == 0.0 {
                            None
                        } else {
                            Some(Value::float(a / b))
                        }
                    }
                    CoreOp::Rem => {
                        if b == 0.0 {
                            None
                        } else {
                            Some(Value::float(a % b))
                        }
                    }
                    CoreOp::Pow => Some(Value::float(if b == 0.0 {
                        1.0
                    } else if b == 1.0 {
                        a
                    } else if b == 2.0 && a.fract() == 0.0 && a.abs() <= 100_000.0 {
                        a * a
                    } else if b == 3.0 && a.fract() == 0.0 && a.abs() <= 100_000.0 {
                        a * a * a
                    } else {
                        a.powf(b)
                    })),
                    CoreOp::Lt | CoreOp::LtEq | CoreOp::Gt | CoreOp::GtEq => {
                        let ord = a.partial_cmp(&b)?;
                        Some(Value::Bool(match op {
                            CoreOp::Lt => ord == std::cmp::Ordering::Less,
                            CoreOp::LtEq => ord != std::cmp::Ordering::Greater,
                            CoreOp::Gt => ord == std::cmp::Ordering::Greater,
                            _ => ord != std::cmp::Ordering::Less,
                        }))
                    }
                    _ => None,
                },
                // Mixed int/float never mixes implicitly (SPEC 5.2): fall back
                // to the generic path for the exact catchable type error.
                _ => None,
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
fn fast_operand_ref<'a>(
    regs: &'a [Option<Value>],
    proto: &'a CoreProto,
    source: CoreValue,
) -> Option<&'a Value> {
    match source {
        CoreValue::Const(idx) => proto.constants.get(idx as usize),
        CoreValue::Register(reg) => regs.get(reg as usize).and_then(|v| v.as_ref()),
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
fn fast_index_i64(len: usize, i: i64) -> Option<usize> {
    let len = i64::try_from(len).ok()?;
    let idx = if i < 0 { i.checked_add(len)? } else { i };
    if idx < 0 || idx >= len {
        None
    } else {
        Some(idx as usize)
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

/// Resolve a consumed descriptor/place operand exactly like
/// `core_value_take_operand` / `core_place_value_segment`: constants and
/// lexical slots clone, temporary slots use the scalar-aware take helper.
#[inline(always)]
pub(in crate::interpreter) fn fast_take_operand(
    proto: &CoreProto,
    regs: &mut [Option<Value>],
    source: CoreValue,
) -> Option<Value> {
    match source {
        CoreValue::Const(idx) => proto.constants.get(idx as usize).cloned(),
        CoreValue::Register(reg) => {
            let reg = reg as usize;
            if reg >= proto.local_count as usize {
                core_take_temp_slot(regs.get_mut(reg)?)
            } else {
                regs.get(reg).and_then(|value| value.clone())
            }
        }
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
            Value::Number(Number::Int(i)) => Some(Value::int(!i)),
            _ => None,
        },
        _ => None,
    }
}

/// Execute one non-WIDE core instruction directly on the active frame.
/// Returns `true` only when it completed with the same state/ip changes as
/// `vm_core_step`; on `false` nothing was mutated and the caller runs the
/// generic step.
/// Execute one compact FOR_NEXT word (range or generic iteration) directly.
/// Factored out so LOOP_JUMP back-edge fusion never recurses into the full
/// dispatch match, allowing the fast step itself to inline into the VM loop.
#[inline(always)]
fn fast_for_next_step(
    proto: &CoreProto,
    word: u32,
    regs: &mut [Option<Value>],
    loop_states: &mut [Option<LoopState>],
    safepoint_inactive: bool,
    start_ip: usize,
) -> Option<usize> {
    let a = word_a(word);
    let b = word_b(word);
    let next = start_ip + 1;
    let base = a as usize;
    let desc = proto.for_descs.get(b as usize)?;
    match desc {
        CoreForDesc::RangeNext {
            item,
            done,
            backedge_safepoint,
            clear,
            ..
        } => {
            if *backedge_safepoint && !safepoint_inactive {
                return None;
            }
            if clear.is_some() {
                return None;
            }
            let (item, done) = (*item as usize, *done as usize);
            if item >= regs.len() || done > proto.code.len() || base >= loop_states.len() {
                return None;
            }
            match loop_states[base] {
                Some(LoopState::Range {
                    cur,
                    step,
                    remaining,
                }) if remaining > 0 => {
                    regs[item] = Some(Value::int(cur));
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
                    Some(next)
                }
                _ => {
                    if item >= proto.local_count as usize {
                        regs[item] = Some(Value::None);
                    }
                    Some(done)
                }
            }
        }
        CoreForDesc::IterNext {
            item,
            done,
            backedge_safepoint,
            clear,
        } => {
            if *backedge_safepoint && !safepoint_inactive {
                return None;
            }
            if clear.is_some() {
                return None;
            }
            let (item, done) = (*item as usize, *done as usize);
            if item >= regs.len() || done > proto.code.len() || base >= loop_states.len() {
                return None;
            }
            let Some(LoopState::Iter { kind, idx }) = loop_states[base] else {
                if item >= proto.local_count as usize {
                    regs[item] = Some(Value::None);
                }
                return Some(done);
            };
            if matches!(kind, LoopIterKind::Host) {
                return None;
            }
            let snapshot = regs.get(base + 1).and_then(|v| v.as_ref());
            let next_item = loop_snapshot_next(snapshot, kind, idx);
            if let Some((value, next_idx)) = next_item {
                regs[item] = Some(value);
                loop_states[base] = Some(LoopState::Iter {
                    kind,
                    idx: next_idx,
                });
                Some(next)
            } else {
                if item >= proto.local_count as usize {
                    regs[item] = Some(Value::None);
                }
                Some(done)
            }
        }
        _ => None,
    }
}

#[inline(always)]
fn fast_finish_call(
    proto: &CoreProto,
    regs: &mut [Option<Value>],
    desc: &CoreCallDesc,
    a_idx: usize,
    result: Value,
    ip: &mut usize,
    next: usize,
) -> bool {
    if a_idx >= regs.len() {
        return false;
    }
    for source in &desc.args {
        if let CoreValue::Register(reg) = *source {
            let reg = reg as usize;
            if reg >= proto.local_count as usize && reg < regs.len() {
                core_release_temp_slot(&mut regs[reg]);
            }
        }
    }
    regs[a_idx] = if desc.discard {
        Some(Value::None)
    } else {
        Some(result)
    };
    *ip = next;
    true
}

#[inline(always)]
fn fast_finish_method_result(
    proto: &CoreProto,
    regs: &mut [Option<Value>],
    desc: &CoreMethodDesc,
    a_idx: usize,
    result: Value,
    ip: &mut usize,
    next: usize,
) -> bool {
    regs[a_idx] = if desc.discard {
        Some(Value::None)
    } else {
        Some(result)
    };
    *ip = next;
    if !desc.discard {
        if let Some(fused_ip) = fast_fuse_after_call(proto, regs, next, a_idx as u32) {
            *ip = fused_ip;
        }
    }
    true
}

/// Fuse a completed single-argument builtin call with the immediately
/// following binary operation or branch that reads its result register.
/// Returns the next instruction pointer on success, or `None` to leave the
/// following instruction for the normal dispatch step.
#[inline(always)]
fn fast_fuse_after_call(
    proto: &CoreProto,
    regs: &mut [Option<Value>],
    next_ip: usize,
    call_dst: u32,
) -> Option<usize> {
    if call_dst >= 0x80 {
        return None;
    }
    let next_word = *proto.code.get(next_ip)?;
    if word_opcode(next_word) == CoreOp::Wide.opcode() {
        return None;
    }
    let op = CoreOp::from_opcode(word_opcode(next_word))?;
    if op == CoreOp::JumpIfFalse {
        if word_a(next_word) != call_dst {
            return None;
        }
        let a = call_dst as usize;
        if a >= regs.len() {
            return None;
        }
        let cond = regs[a].as_ref()?;
        let next_after = if !cond.truthy() {
            let delta = sign_extend_16(next_word >> 16);
            let target = next_ip as i64 + delta as i64;
            if target < 0 || target as usize > proto.code.len() {
                return None;
            }
            target as usize
        } else {
            next_ip + 1
        };
        if !proto.consume_masks.is_empty() {
            if let Some(&mask) = proto.consume_masks.get(next_ip) {
                if mask & 1 != 0 && a >= proto.local_count as usize {
                    regs[a] = Some(Value::None);
                }
            }
        }
        return Some(next_after);
    }
    if !matches!(
        op,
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
            | CoreOp::GtEq
    ) {
        return None;
    }
    let b = word_b(next_word);
    let c = word_c(next_word);
    let uses_b = b & COMPACT_CONST_FLAG == 0 && b as u32 == call_dst;
    let uses_c = c & COMPACT_CONST_FLAG == 0 && c as u32 == call_dst;
    if !uses_b && !uses_c {
        return None;
    }
    let a_dest = word_a(next_word) as usize;
    if a_dest >= regs.len() {
        return None;
    }
    let out = {
        let l = fast_compact_rk_ref(regs, proto, b)?;
        let r = fast_compact_rk_ref(regs, proto, c)?;
        fast_binary_value(op, l, r)?
    };
    let branch_truthy = out.truthy();
    regs[a_dest] = Some(out);
    if !proto.consume_masks.is_empty() {
        if let Some(&mask) = proto.consume_masks.get(next_ip) {
            if mask & 1 != 0 && b & COMPACT_CONST_FLAG == 0 {
                let reg = b as usize;
                if reg >= proto.local_count as usize && reg < regs.len() {
                    regs[reg] = Some(Value::None);
                }
            }
            if mask & 2 != 0 && c & COMPACT_CONST_FLAG == 0 {
                let reg = c as usize;
                if reg >= proto.local_count as usize && reg < regs.len() {
                    regs[reg] = Some(Value::None);
                }
            }
        }
    }
    if matches!(
        op,
        CoreOp::Eq | CoreOp::NotEq | CoreOp::Lt | CoreOp::LtEq | CoreOp::Gt | CoreOp::GtEq
    ) {
        if let Some(&branch_word) = proto.code.get(next_ip + 1) {
            if word_opcode(branch_word) == CoreOp::JumpIfFalse.opcode()
                && word_a(branch_word) == a_dest as u32
            {
                let delta = sign_extend_16(branch_word >> 16);
                let target = (next_ip + 1) as i64 + delta as i64;
                if target >= 0 && target as usize <= proto.code.len() {
                    return Some(if branch_truthy {
                        next_ip + 2
                    } else {
                        target as usize
                    });
                }
            }
        }
    }
    Some(next_ip + 1)
}

#[inline(always)]
fn fast_single_arg_builtin(
    name: &str,
    proto: &CoreProto,
    regs: &[Option<Value>],
    source: CoreValue,
) -> Option<Value> {
    let arg = fast_operand_ref(regs, proto, source)?;
    match name {
        "float" => match arg {
            Value::Number(Number::Int(i)) => Some(Value::float(*i as f64)),
            Value::Number(Number::Float(f)) => Some(Value::float(*f)),
            Value::Bool(b) => Some(Value::float(f64::from(*b as u8))),
            _ => None,
        },
        "integer" => match arg {
            Value::Number(Number::Int(i)) => Some(Value::int(*i)),
            Value::Number(Number::Float(f)) => {
                let t = f.trunc();
                if f.is_finite()
                    && t >= -9223372036854775808.0
                    && t < 9223372036854775808.0
                {
                    Some(Value::int(t as i64))
                } else {
                    None
                }
            }
            Value::Bool(b) => Some(Value::int(i64::from(*b))),
            _ => None,
        },
        "boolean" => Some(Value::Bool(arg.truthy())),
        "type" => Some(arg.type_name_value()),
        "length" => fast_length(arg).map(Value::int),
        "string" => match arg {
            Value::Str(_) => Some(arg.clone()),
            _ => None,
        },
        "bytes" => match arg {
            Value::Bytes(_) => Some(arg.clone()),
            _ => None,
        },
        "abs" => match arg {
            Value::Number(Number::Int(i)) => i.checked_abs().map(Value::int),
            Value::Number(Number::Float(f)) => Some(Value::float(f.abs())),
            _ => None,
        },
        _ => None,
    }
}

/// Non-fallible subset of runtime type tests: returns `None` when the
/// descriptor needs nominal/type-registry resolution or function metadata
/// and must go through the generic pattern path.
#[inline(always)]
fn fast_type_test_leaf(desc: &CoreTypeTestDesc, value: &Value) -> Option<bool> {
    match desc {
        CoreTypeTestDesc::Any => Some(true),
        CoreTypeTestDesc::Never => Some(false),
        CoreTypeTestDesc::None => Some(matches!(value, Value::None)),
        CoreTypeTestDesc::Bool => Some(matches!(value, Value::Bool(_))),
        CoreTypeTestDesc::Int => Some(matches!(value, Value::Number(Number::Int(_)))),
        CoreTypeTestDesc::Float => Some(matches!(value, Value::Number(Number::Float(_)))),
        CoreTypeTestDesc::String => Some(matches!(value, Value::Str(_))),
        CoreTypeTestDesc::Bytes => Some(matches!(value, Value::Bytes(_))),
        CoreTypeTestDesc::Error => Some(matches!(value, Value::Error(_))),
        CoreTypeTestDesc::Task(_) => Some(matches!(value, Value::Task(_))),
        CoreTypeTestDesc::Channel(_) => Some(matches!(value, Value::Channel(_))),
        CoreTypeTestDesc::Cell(_) => Some(matches!(value, Value::Cell(_))),
        CoreTypeTestDesc::Iterator(_) => Some(match value {
            Value::Host(host) => host.descriptor().is_iterator(),
            _ => false,
        }),
        _ => None,
    }
}

#[inline]
fn fast_type_test(
    proto: &CoreProto,
    desc: &CoreTypeTestDesc,
    value: &Value,
) -> Option<bool> {
    if let Some(result) = fast_type_test_leaf(desc, value) {
        return Some(result);
    }
    match desc {
        CoreTypeTestDesc::List(inner) => match value {
            Value::List(items) => {
                for item in items.iter() {
                    let matched = match fast_type_test_leaf(inner, item) {
                        Some(result) => result,
                        None => fast_type_test(proto, inner, item)?,
                    };
                    if !matched {
                        return Some(false);
                    }
                }
                Some(true)
            }
            _ => Some(false),
        },
        CoreTypeTestDesc::Map(key_desc, value_desc) => match value {
            Value::Map(pairs) => {
                for (key, val) in pairs.iter() {
                    let key_ok = match fast_type_test_leaf(key_desc, key) {
                        Some(result) => result,
                        None => fast_type_test(proto, key_desc, key)?,
                    };
                    if !key_ok {
                        return Some(false);
                    }
                    let value_ok = match fast_type_test_leaf(value_desc, val) {
                        Some(result) => result,
                        None => fast_type_test(proto, value_desc, val)?,
                    };
                    if !value_ok {
                        return Some(false);
                    }
                }
                Some(true)
            }
            _ => Some(false),
        },
        CoreTypeTestDesc::Optional(inner) => match value {
            Value::None => Some(true),
            other => match fast_type_test_leaf(inner, other) {
                Some(result) => Some(result),
                None => fast_type_test(proto, inner, other),
            },
        },
        CoreTypeTestDesc::Host(name_idx) => {
            let name = proto.names.get(*name_idx as usize)?.as_str();
            Some(match value {
                Value::Host(host) => host.type_name() == name,
                _ => false,
            })
        }
        CoreTypeTestDesc::Function { .. } | CoreTypeTestDesc::Nominal { .. } => None,
        _ => None,
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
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
    callee_protos: &[Rc<CoreProto>],
    leaf_status: &mut [u8],
    leaf_regs: &mut [Option<Value>],
    interp_id: u64,
    ip: &mut usize,
) -> bool {
    let start_ip = *ip;
    let opcode = word_opcode(word);
    // Frame transitions are handled by the dispatch loop's CALL/RETURN
    // bypass; bail before table lookup and operand extraction.
    if opcode == CoreOp::Return.opcode() || opcode == CoreOp::ReturnNone.opcode() {
        return false;
    }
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
            if !proto.consume_masks.is_empty() {
                if let Some(&mask) = proto.consume_masks.get(start_ip) {
                    if mask & 1 != 0 && b >= proto.local_count as usize {
                        regs[b] = Some(Value::None);
                    }
                }
            }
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
            if !proto.consume_masks.is_empty() {
                if let Some(&mask) = proto.consume_masks.get(start_ip) {
                    if mask & 1 != 0 && b & COMPACT_CONST_FLAG == 0 {
                        let reg = b as usize;
                        if reg >= proto.local_count as usize && reg < regs.len() {
                            regs[reg] = Some(Value::None);
                        }
                    }
                    if mask & 2 != 0 && c & COMPACT_CONST_FLAG == 0 {
                        let reg = c as usize;
                        if reg >= proto.local_count as usize && reg < regs.len() {
                            regs[reg] = Some(Value::None);
                        }
                    }
                }
            }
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
                    let Some(fused_ip) = fast_for_next_step(
                        proto,
                        target_word,
                        regs,
                        loop_states,
                        safepoint_inactive,
                        target,
                    ) else {
                        return false;
                    };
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
            let next_ip = if !cond.truthy() {
                let delta = sign_extend_16(word >> 16);
                let target = start_ip as i64 + delta as i64;
                if target < 0 || target as usize > proto.code.len() {
                    return false;
                }
                target as usize
            } else {
                next
            };
            if !proto.consume_masks.is_empty() {
                if let Some(&mask) = proto.consume_masks.get(start_ip) {
                    if mask & 1 != 0 && a >= proto.local_count as usize {
                        regs[a] = Some(Value::None);
                    }
                }
            }
            *ip = next_ip;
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
        CoreOp::ForPrepare => {
            let Some(desc) = proto.for_descs.get(b as usize) else {
                return false;
            };
            let base = a as usize;
            if base.saturating_add(4) > regs.len() || base >= loop_states.len() {
                return false;
            }
            match desc {
                CoreForDesc::PrepareRange { start, stop, step } => {
                    let Some(start_val) = fast_operand_ref(regs, proto, *start) else {
                        return false;
                    };
                    let Some(stop_val) = fast_operand_ref(regs, proto, *stop) else {
                        return false;
                    };
                    let (Value::Number(Number::Int(start_i)), Value::Number(Number::Int(stop_i))) =
                        (start_val, stop_val)
                    else {
                        return false;
                    };
                    let start_i = *start_i;
                    let stop_i = *stop_i;
                    let step_i = match step {
                        Some(source) => match fast_operand_ref(regs, proto, *source) {
                            Some(Value::Number(Number::Int(step))) if *step != 0 => *step,
                            _ => return false,
                        },
                        None => 1,
                    };
                    let remaining = if (step_i > 0 && start_i >= stop_i)
                        || (step_i < 0 && start_i <= stop_i)
                    {
                        0usize
                    } else {
                        let diff = (stop_i as i128 - start_i as i128).unsigned_abs();
                        let step_abs = (step_i as i128).unsigned_abs();
                        let count = (diff + step_abs - 1) / step_abs;
                        if count > 10_000_000 {
                            return false;
                        }
                        count as usize
                    };
                    regs[base] = Some(Value::None);
                    regs[base + 1] = Some(Value::None);
                    regs[base + 2] = Some(Value::None);
                    regs[base + 3] = Some(Value::None);
                    loop_states[base] = Some(LoopState::Range {
                        cur: start_i,
                        step: step_i,
                        remaining,
                    });
                    *ip = next;
                    true
                }
                CoreForDesc::PrepareIter => {
                    let Some(iter_val) = regs.get(base).and_then(|v| v.as_ref()) else {
                        return false;
                    };
                    let kind = match iter_val {
                        Value::List(_) => LoopIterKind::List,
                        Value::Map(_) => LoopIterKind::Map,
                        Value::Bytes(_) => LoopIterKind::Bytes,
                        Value::Str(_) => LoopIterKind::Str,
                        _ => return false,
                    };
                    let iter_val = regs[base].take().expect("checked above");
                    regs[base + 1] = Some(iter_val);
                    regs[base + 2] = Some(Value::None);
                    regs[base + 3] = Some(Value::None);
                    loop_states[base] = Some(LoopState::Iter { kind, idx: 0 });
                    *ip = next;
                    true
                }
                _ => false,
            }
        }
        CoreOp::ForNext => {
            let Some(next_ip) = fast_for_next_step(
                proto,
                word,
                regs,
                loop_states,
                safepoint_inactive,
                start_ip,
            ) else {
                return false;
            };
            *ip = next_ip;
            true
        }
        CoreOp::MakeList => {
            let Some(desc) = proto.list_descs.get(b as usize) else {
                return false;
            };
            let a_idx = a as usize;
            if a_idx >= regs.len() {
                return false;
            }
            for item in &desc.items {
                let exists = match *item {
                    CoreValue::Const(idx) => proto.constants.get(idx as usize).is_some(),
                    CoreValue::Register(reg) => regs
                        .get(reg as usize)
                        .and_then(|v| v.as_ref())
                        .is_some(),
                };
                if !exists {
                    return false;
                }
            }
            for (idx, item) in desc.items.iter().enumerate() {
                if let CoreValue::Register(reg) = *item {
                    let reg = reg as usize;
                    if reg >= proto.local_count as usize
                        && !regs
                            .get(reg)
                            .and_then(|v| v.as_ref())
                            .is_some_and(core_scalar_value)
                        && desc.items[..idx]
                            .iter()
                            .any(|prev| matches!(prev, CoreValue::Register(p) if *p as usize == reg))
                    {
                        return false;
                    }
                }
            }
            let mut items = Vec::with_capacity(desc.items.len());
            for item in &desc.items {
                let Some(value) = fast_take_operand(proto, regs, *item) else {
                    return false;
                };
                items.push(value);
            }
            regs[a_idx] = Some(Value::list(items));
            *ip = next;
            true
        }
        CoreOp::TestPattern => {
            let Some(desc) = proto.patterns.get(a as usize) else {
                return false;
            };
            let b_idx = b as usize;
            let c_idx = c as usize;
            if b_idx >= regs.len() || c_idx >= regs.len() {
                return false;
            }
            let Some(value) = regs[b_idx].as_ref() else {
                return false;
            };
            let matched = match desc {
                CorePattern::Wildcard => true,
                CorePattern::Literal(idx) => {
                    let Some(literal) = proto.constants.get(*idx as usize) else {
                        return false;
                    };
                    literal == value
                }
                CorePattern::TypeTest(test) => {
                    let Some(matched) = fast_type_test(proto, test, value) else {
                        return false;
                    };
                    matched
                }
                _ => return false,
            };
            regs[c_idx] = Some(Value::Bool(matched));
            // Fuse an immediately following JUMP_IF_FALSE on the test result
            // (the common `if x is T` shape) into this dispatch step.
            if let Some(&next_word) = proto.code.get(next) {
                if word_opcode(next_word) == CoreOp::JumpIfFalse.opcode()
                    && word_a(next_word) == c
                {
                    let delta = sign_extend_16(next_word >> 16);
                    let target = next as i64 + delta as i64;
                    if target >= 0 && target as usize <= proto.code.len() {
                        *ip = if matched {
                            next + 1
                        } else {
                            target as usize
                        };
                        return true;
                    }
                }
            }
            *ip = next;
            true
        }
        CoreOp::Construct => {
            let Some(desc) = proto.constructs.get(b as usize) else {
                return false;
            };
            let CoreConstructDesc::Construct {
                head: CoreConstructHead::Value(CoreValue::Const(head_idx)),
                fields,
            } = desc
            else {
                return false;
            };
            let Some(Value::RecordType(record_type)) = proto.constants.get(*head_idx as usize)
            else {
                return false;
            };
            let declared = record_type.fields();
            if declared.len() != fields.len()
                || fields.len() != fields.iter().zip(declared.iter()).filter(|((name_idx, _), decl)| {
                    proto
                        .names
                        .get(*name_idx as usize)
                        .is_some_and(|name| name == *decl)
                }).count()
                || declared.iter().enumerate().any(|(idx, name)| declared[..idx].contains(name))
            {
                return false;
            }
            let a_idx = a as usize;
            if a_idx >= regs.len() {
                return false;
            }
            for (_, source) in fields {
                let exists = match *source {
                    CoreValue::Const(idx) => proto.constants.get(idx as usize).is_some(),
                    CoreValue::Register(reg) => regs
                        .get(reg as usize)
                        .and_then(|v| v.as_ref())
                        .is_some(),
                };
                if !exists {
                    return false;
                }
            }
            for (idx, (_, source)) in fields.iter().enumerate() {
                if let CoreValue::Register(reg) = *source {
                    let reg = reg as usize;
                    if reg >= proto.local_count as usize
                        && !regs
                            .get(reg)
                            .and_then(|v| v.as_ref())
                            .is_some_and(core_scalar_value)
                        && fields[..idx].iter().any(|(_, prev)| {
                            matches!(prev, CoreValue::Register(p) if *p as usize == reg)
                        })
                    {
                        return false;
                    }
                }
            }
            let record_type = record_type.clone();
            let mut values = Vec::with_capacity(declared.len());
            for (_, source) in fields {
                let Some(value) = fast_take_operand(proto, regs, *source) else {
                    return false;
                };
                values.push(value);
            }
            regs[a_idx] = Some(Value::Record(Rc::new(RecordVal {
                typ: record_type,
                fields: values,
            })));
            *ip = next;
            true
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
            let Some(key_ref) = key_ref else {
                return false;
            };
            let out = match base {
                Value::Map(_) => {
                    let Value::Number(Number::Int(_)) = key_ref else {
                        return false;
                    };
                    let Some(found) = base.map_get(key_ref) else {
                        return false;
                    };
                    found.clone()
                }
                _ => {
                    let Value::Number(Number::Int(i)) = key_ref else {
                        return false;
                    };
                    let Some(out) = fast_index_int(base, *i) else {
                        return false;
                    };
                    out
                }
            };
            let a_idx = a as usize;
            if a_idx >= regs.len() {
                return false;
            }
            regs[a_idx] = Some(out);
            if desc.consume_base {
                regs[b as usize] = Some(Value::None);
            }
            *ip = next;
            true
        }
        CoreOp::GetAttr => {
            let Some(desc) = proto.attr_descs.get(c as usize) else {
                return false;
            };
            if desc.export.is_some() {
                return false;
            }
            let a_idx = a as usize;
            let b_idx = b as usize;
            if a_idx >= regs.len() || b_idx >= regs.len() {
                return false;
            }
            let Some(name) = proto.names.get(desc.name as usize).map(String::as_str) else {
                return false;
            };
            let Some(base) = regs[b_idx].as_ref() else {
                return false;
            };
            let value = match base {
                Value::Record(rec) => rec
                    .typ
                    .field_position(name)
                    .and_then(|pos| rec.fields.get(pos).cloned()),
                Value::Map(_) => base.map_get_str(name).cloned(),
                Value::EnumType(decl) => decl
                    .variant_position(name)
                    .filter(|&idx| {
                        decl.variants()
                            .get(idx)
                            .is_some_and(|variant| variant.fields().is_empty())
                    })
                    .map(|idx| decl.nullary_value(idx)),
                _ => None,
            };
            let Some(value) = value else {
                return false;
            };
            regs[a_idx] = Some(value);
            if desc.consume_base {
                regs[b_idx] = Some(Value::None);
            }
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
                MethodId::Copy => {
                    if !desc.args.is_empty() {
                        return false;
                    }
                    let result = match &desc.receiver {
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
                            value.clone()
                        }
                        CoreMethodReceiver::Value(source) => {
                            let Some(value) = fast_take_operand(proto, regs, *source) else {
                                return false;
                            };
                            value
                        }
                    };
                    fast_finish_method_result(proto, regs, desc, a_idx, result, ip, next)
                }
                MethodId::Get => {
                    if !matches!(desc.args.len(), 1 | 2) {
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
                    if !matches!(regs.get(local as usize), Some(Some(Value::Map(_)))) {
                        return false;
                    }
                    let key_source = desc.args[0];
                    let default_source = desc.args.get(1).copied();
                    let Some(key_ref) = fast_operand_ref(regs, proto, key_source) else {
                        return false;
                    };
                    if validate_map_key(key_ref, 0).is_err() {
                        return false;
                    }
                    // Only arguments whose evaluation has no observable
                    // temporary-consume effect may be short-circuited here:
                    // constants, lexical locals, and scalar temporaries.
                    match key_source {
                        CoreValue::Const(_) => {}
                        CoreValue::Register(reg) => {
                            let reg = reg as usize;
                            if reg >= proto.local_count as usize
                                && !regs
                                    .get(reg)
                                    .and_then(|v| v.as_ref())
                                    .is_some_and(core_scalar_value)
                            {
                                return false;
                            }
                        }
                    }
                    if let Some(source) = default_source {
                        match source {
                            CoreValue::Const(idx) => {
                                if proto.constants.get(idx as usize).is_none() {
                                    return false;
                                }
                            }
                            CoreValue::Register(reg) => {
                                let reg = reg as usize;
                                let Some(Some(value)) = regs.get(reg) else {
                                    return false;
                                };
                                if reg >= proto.local_count as usize
                                    && !core_scalar_value(value)
                                {
                                    return false;
                                }
                            }
                        }
                    }
                    let result = match regs.get(local as usize) {
                        Some(Some(map_value @ Value::Map(_))) => match map_value.map_get(key_ref) {
                            Some(found) => found.clone(),
                            None => match default_source {
                                None => Value::None,
                                Some(CoreValue::Const(idx)) => {
                                    proto.constants[idx as usize].clone()
                                }
                                Some(CoreValue::Register(reg)) => regs
                                    .get(reg as usize)
                                    .and_then(|v| v.as_ref())
                                    .cloned()
                                    .unwrap_or(Value::None),
                            },
                        },
                        _ => return false,
                    };
                    fast_finish_method_result(proto, regs, desc, a_idx, result, ip, next)
                }
                MethodId::Find => {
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
                    let Some(Some(Value::Str(text))) = regs.get(local as usize) else {
                        return false;
                    };
                    let arg_source = desc.args[0];
                    let Some(Value::Str(needle)) = fast_operand_ref(regs, proto, arg_source)
                    else {
                        return false;
                    };
                    let text_str = text.as_str();
                    let needle_str = needle.as_str();
                    let result = match text_str.find(needle_str) {
                        Some(byte) => {
                            if text.is_ascii() {
                                byte as i64
                            } else {
                                text_str[..byte].chars().count() as i64
                            }
                        }
                        None => -1,
                    };
                    if let CoreValue::Register(reg) = arg_source {
                        let reg = reg as usize;
                        if reg >= proto.local_count as usize {
                            drop(core_take_temp_slot(&mut regs[reg]));
                        }
                    }
                    regs[a_idx] = if desc.discard {
                        Some(Value::None)
                    } else {
                        Some(Value::int(result))
                    };
                    *ip = next;
                    true
                }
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
                    regs[a_idx] = if desc.discard {
                        Some(Value::None)
                    } else {
                        Some(Value::int(len))
                    };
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
                    let arg_source = desc.args[0];
                    match place.segments.as_slice() {
                        [] => {
                            let CoreSlotRef::Local(local) = place.root else {
                                return false;
                            };
                            let local = local as usize;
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
                        [CorePlaceSegment::Index(key_source)] => {
                            // Nested list append/adjoining: adj[u].append(v).
                            // Validate key, bounds, target-list shape, and the
                            // argument before touching any storage.
                            let CoreSlotRef::Local(local) = place.root else {
                                return false;
                            };
                            let local = local as usize;
                            if let CoreValue::Register(reg) = arg_source {
                                if reg as usize == local {
                                    return false;
                                }
                            }
                            let key_ref = match key_source {
                                CoreValue::Const(idx) => proto.constants.get(*idx as usize),
                                CoreValue::Register(reg) => {
                                    regs.get(*reg as usize).and_then(|v| v.as_ref())
                                }
                            };
                            let Some(Value::Number(Number::Int(i))) = key_ref else {
                                return false;
                            };
                            let Some(Some(Value::List(root_rc))) = regs.get(local) else {
                                return false;
                            };
                            let len = root_rc.len() as i64;
                            let idx = if *i < 0 {
                                match i.checked_add(len) {
                                    Some(idx) => idx,
                                    None => return false,
                                }
                            } else {
                                *i
                            };
                            if idx < 0 || idx >= len {
                                return false;
                            }
                            if !matches!(root_rc.get(idx as usize), Some(Value::List(_))) {
                                return false;
                            }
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
                                CoreValue::Const(idx) => proto.constants[idx as usize].clone(),
                                CoreValue::Register(reg) => {
                                    let reg = reg as usize;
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
                            let Some(Some(root_value)) = regs.get_mut(local) else {
                                return false;
                            };
                            let Ok(root_items) = root_value.make_list_mut() else {
                                return false;
                            };
                            let Some(element) = root_items.get_mut(idx as usize) else {
                                return false;
                            };
                            let Ok(sub_items) = element.make_list_mut_reserve(1) else {
                                return false;
                            };
                            sub_items.push(arg);
                            regs[a_idx] = Some(Value::None);
                            *ip = next;
                            true
                        }
                        _ => false,
                    }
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
                    regs[a_idx] = if desc.discard {
                        Some(Value::None)
                    } else {
                        Some(popped)
                    };
                    *ip = next;
                    true
                }
                MethodId::Contains | MethodId::Has => {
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
                    if !matches!(
                        regs.get(local),
                        Some(Some(Value::Map(_)))
                    ) {
                        return false;
                    }
                    let arg_source = desc.args[0];
                    let key_ref = match arg_source {
                        CoreValue::Const(idx) => proto.constants.get(idx as usize),
                        CoreValue::Register(reg) => {
                            regs.get(reg as usize).and_then(|v| v.as_ref())
                        }
                    };
                    let Some(key_ref) = key_ref else {
                        return false;
                    };
                    if !matches!(key_ref, Value::Number(Number::Int(_)))
                        && validate_map_key(key_ref, 0).is_err()
                    {
                        return false;
                    }
                    let Some(key) = fast_take_operand(proto, regs, arg_source) else {
                        return false;
                    };
                    let found = match regs.get(local).and_then(|v| v.as_ref()) {
                        Some(value @ Value::Map(_)) => value.map_get(&key).is_some(),
                        _ => return false,
                    };
                    regs[a_idx] = if desc.discard {
                        Some(Value::None)
                    } else {
                        Some(Value::Bool(found))
                    };
                    *ip = next;
                    true
                }
                MethodId::Remove => {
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
                    if !matches!(
                        regs.get(local),
                        Some(Some(Value::Map(_)))
                    ) {
                        return false;
                    }
                    let arg_source = desc.args[0];
                    let key_ref = match arg_source {
                        CoreValue::Const(idx) => proto.constants.get(idx as usize),
                        CoreValue::Register(reg) => {
                            regs.get(reg as usize).and_then(|v| v.as_ref())
                        }
                    };
                    // Restrict to integer keys: map_remove on these can never
                    // disagree with the pre-check, and scalar temp consumption
                    // is side-effect free if the call falls back.
                    let Some(key_ref) = key_ref else {
                        return false;
                    };
                    let Value::Number(Number::Int(_)) = key_ref else {
                        return false;
                    };
                    let present = match regs.get(local).and_then(|v| v.as_ref()) {
                        Some(value @ Value::Map(_)) => value.map_get(key_ref).is_some(),
                        _ => false,
                    };
                    if !present {
                        return false;
                    }
                    let Some(key) = fast_take_operand(proto, regs, arg_source) else {
                        return false;
                    };
                    let removed = match regs.get_mut(local) {
                        Some(Some(value)) => match value.map_remove(&key) {
                            Ok(Some(removed)) => removed,
                            _ => return false,
                        },
                        _ => return false,
                    };
                    regs[a_idx] = if desc.discard {
                        Some(Value::None)
                    } else {
                        Some(removed)
                    };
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
            if desc.op.is_some() {
                return false;
            }
            let root = desc.place.root;
            if desc.place.segments.len() == 1 {
                let CorePlaceSegment::Index(key_source) = desc.place.segments[0] else {
                    return false;
                };
                // Dominant list-element store shape: local root, integer
                // index, plain assignment. Validate everything before
                // consuming the RHS so fallback stays side-effect free.
                if let CoreSlotRef::Local(slot) = root {
                    let slot = slot as usize;
                    if matches!(regs.get(slot), Some(Some(Value::List(_)))) {
                        let key_ref = match key_source {
                            CoreValue::Const(idx) => proto.constants.get(idx as usize),
                            CoreValue::Register(reg) => {
                                regs.get(reg as usize).and_then(|v| v.as_ref())
                            }
                        };
                        let Some(key_ref) = key_ref else {
                            return false;
                        };
                        let Value::Number(Number::Int(i)) = key_ref else {
                            return false;
                        };
                        let Some(Value::List(items)) =
                            regs.get(slot).and_then(|v| v.as_ref())
                        else {
                            return false;
                        };
                        let len = items.len() as i64;
                        let idx = if *i < 0 {
                            match i.checked_add(len) {
                                Some(idx) => idx,
                                None => return false,
                            }
                        } else {
                            *i
                        };
                        if idx < 0 || idx >= len {
                            return false;
                        }
                        let Some(rhs) = fast_take_operand(proto, regs, desc.value) else {
                            return false;
                        };
                        let Some(Some(value)) = regs.get_mut(slot) else {
                            return false;
                        };
                        let items = value.make_list_mut().expect("checked list root");
                        items[idx as usize] = rhs;
                        *ip = next;
                        return true;
                    }
                }
                // A consumed temporary cannot feed both the value and the
                // index without the first take clearing it; leave that rare
                // shape to the generic path.
                if let (CoreValue::Register(rv), CoreValue::Register(rk)) =
                    (desc.value, key_source)
                {
                    if rv == rk && rv as usize >= proto.local_count as usize {
                        return false;
                    }
                }
                #[derive(Clone, Copy)]
                enum RootSlot {
                    Local(usize),
                    Global(usize),
                }
                let slot = match root {
                    CoreSlotRef::Local(slot) => RootSlot::Local(slot as usize),
                    CoreSlotRef::Global(slot) => RootSlot::Global(slot as usize),
                    _ => return false,
                };
                let in_bounds = match slot {
                    RootSlot::Local(slot) => slot < regs.len(),
                    RootSlot::Global(slot) => slot < global_slots.len(),
                };
                if !in_bounds {
                    return false;
                }
                let root_ref = match slot {
                    RootSlot::Local(slot) => regs[slot].as_ref(),
                    RootSlot::Global(slot) => global_slots[slot].as_ref(),
                };
                let Some(root_ref) = root_ref else {
                    return false;
                };
                let is_list = match root_ref {
                    Value::List(_) => true,
                    Value::Map(_) => false,
                    _ => return false,
                };
                let key_ref = match key_source {
                    CoreValue::Const(idx) => proto.constants.get(idx as usize),
                    CoreValue::Register(reg) => {
                        regs.get(reg as usize).and_then(|v| v.as_ref())
                    }
                };
                let Some(key_ref) = key_ref else {
                    return false;
                };
                let list_pos = if is_list {
                    let Value::Number(Number::Int(i)) = key_ref else {
                        return false;
                    };
                    let Value::List(items) = root_ref else {
                        unreachable!();
                    };
                    let len = items.len() as i64;
                    let idx = if *i < 0 {
                        match i.checked_add(len) {
                            Some(idx) => idx,
                            None => return false,
                        }
                    } else {
                        *i
                    };
                    if idx < 0 || idx >= len {
                        return false;
                    }
                    idx as usize
                } else {
                    if !matches!(key_ref, Value::Number(Number::Int(_)))
                        && validate_map_key(key_ref, 0).is_err()
                    {
                        return false;
                    }
                    0
                };
                // Validate the RHS source before consuming either operand.
                match desc.value {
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
                let Some(rhs) = fast_take_operand(proto, regs, desc.value) else {
                    return false;
                };
                let Some(key_value) = fast_take_operand(proto, regs, key_source) else {
                    return false;
                };
                let value_ref = match slot {
                    RootSlot::Local(slot) => regs[slot].as_mut(),
                    RootSlot::Global(slot) => global_slots[slot].as_mut(),
                };
                let Some(value) = value_ref else {
                    return false;
                };
                match value {
                    Value::List(_) => {
                        let items = value.make_list_mut().expect("checked list root");
                        items[list_pos] = rhs;
                    }
                    Value::Map(_) => {
                        value
                            .map_insert(key_value, rhs)
                            .expect("checked map root");
                    }
                    _ => return false,
                }
                *ip = next;
                return true;
            }
            if desc.place.segments.len() == 2 {
                let (
                    CorePlaceSegment::Index(key0),
                    CorePlaceSegment::Index(key1),
                ) = (desc.place.segments[0], desc.place.segments[1])
                else {
                    return false;
                };
                let CoreSlotRef::Local(slot) = root else {
                    return false;
                };
                let slot = slot as usize;
                let Some(Some(Value::List(root_rc))) = regs.get(slot) else {
                    return false;
                };
                let Some(Value::Number(Number::Int(i0))) =
                    fast_operand_ref(regs, proto, key0)
                else {
                    return false;
                };
                let Some(idx0) = fast_index_i64(root_rc.len(), *i0) else {
                    return false;
                };
                let Some(Value::List(row_rc)) = root_rc.get(idx0) else {
                    return false;
                };
                let row_len = row_rc.len();
                let Some(Value::Number(Number::Int(i1))) =
                    fast_operand_ref(regs, proto, key1)
                else {
                    return false;
                };
                let Some(idx1) = fast_index_i64(row_len, *i1) else {
                    return false;
                };
                if let CoreValue::Register(rv) = desc.value {
                    if rv as usize >= proto.local_count as usize {
                        let aliases_key = matches!(key0, CoreValue::Register(k) if k == rv)
                            || matches!(key1, CoreValue::Register(k) if k == rv);
                        if aliases_key {
                            return false;
                        }
                    }
                }
                match desc.value {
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
                let Some(rhs) = fast_take_operand(proto, regs, desc.value) else {
                    return false;
                };
                let Some(Some(root_value)) = regs.get_mut(slot) else {
                    return false;
                };
                let items = root_value.make_list_mut().expect("checked list root");
                let row = items.get_mut(idx0).expect("checked row index");
                let row_items = row.make_list_mut().expect("checked row list");
                *row_items.get_mut(idx1).expect("checked cell index") = rhs;
                *ip = next;
                return true;
            }
            if !desc.place.segments.is_empty() {
                return false;
            }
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
        CoreOp::Call => {
            let Some(desc) = proto.calls.get(b as usize) else {
                return false;
            };
            let static_builtin_name: Option<&str> = if let CoreValue::Const(callee_idx) = desc.callee {
                match proto.constants.get(callee_idx as usize) {
                    Some(Value::BuiltinRef(name)) => Some(*name),
                    Some(Value::Builtin(name)) => Some(name.as_str()),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(callee_name) = static_builtin_name {
                if !desc.kwargs.is_empty() {
                    return false;
                }
                if desc.args.len() == 1 {
                    let a_idx = a as usize;
                    if a_idx >= regs.len() {
                        return false;
                    }
                    if let Some(result) =
                        fast_single_arg_builtin(callee_name, proto, regs, desc.args[0])
                    {
                        let finished =
                            fast_finish_call(proto, regs, desc, a_idx, result, ip, next);
                        if finished && !desc.discard {
                            if let Some(fused_ip) =
                                fast_fuse_after_call(proto, regs, next, a_idx as u32)
                            {
                                *ip = fused_ip;
                            }
                        }
                        return finished;
                    }
                }
                let Some(builtin_id) = levitas_stdlib::BuiltinId::from_name(callee_name) else {
                    return false;
                };
                if builtin_id == levitas_stdlib::BuiltinId::Length && desc.args.len() == 1 {
                    let arg_source = desc.args[0];
                    let len = match arg_source {
                        CoreValue::Const(idx) => {
                            let Some(value) = proto.constants.get(idx as usize) else {
                                return false;
                            };
                            match fast_length(value) {
                                Some(len) => len,
                                None => return false,
                            }
                        }
                        CoreValue::Register(reg) => {
                            let reg = reg as usize;
                            let Some(Some(value)) = regs.get(reg) else {
                                return false;
                            };
                            let Some(len) = fast_length(value) else {
                                return false;
                            };
                            if reg >= proto.local_count as usize {
                                core_release_temp_slot(&mut regs[reg]);
                            }
                            len
                        }
                    };
                    let a_idx = a as usize;
                    if a_idx >= regs.len() {
                        return false;
                    }
                    regs[a_idx] = if desc.discard {
                        Some(Value::None)
                    } else {
                        Some(Value::int(len))
                    };
                    *ip = next;
                    return true;
                }
                if !builtin_id.is_pure() || desc.args.len() > 8 {
                    return false;
                }
                let a_idx = a as usize;
                if a_idx >= regs.len() {
                    return false;
                }
                let arg_len = desc.args.len();
                let line = proto.line_for(start_ip) as usize;
                let result = {
                    let none_holder = Value::None;
                    let mut refs: [&Value; 8] = [&none_holder; 8];
                    for (i, source) in desc.args.iter().enumerate() {
                        let value = match *source {
                            CoreValue::Const(idx) => match proto.constants.get(idx as usize) {
                                Some(value) => value,
                                None => return false,
                            },
                            CoreValue::Register(reg) => {
                                let reg = reg as usize;
                                match regs.get(reg).and_then(|v| v.as_ref()) {
                                    Some(value) => value,
                                    None => return false,
                                }
                            }
                        };
                        refs[i] = value;
                    }
                    match levitas_stdlib::call_builtin_id_pure_borrowed(
                        builtin_id,
                        &refs[..arg_len],
                        line,
                    ) {
                        Ok(value) => Some(value),
                        Err(_) => None,
                    }
                };
                let Some(result) = result else {
                    return false;
                };
                for source in &desc.args {
                    if let CoreValue::Register(reg) = *source {
                        let reg = reg as usize;
                        if reg >= proto.local_count as usize {
                            core_release_temp_slot(&mut regs[reg]);
                        }
                    }
                }
                regs[a_idx] = if desc.discard {
                    Some(Value::None)
                } else {
                    Some(result)
                };
                *ip = next;
                return true;
            }
            // User-function fast path: only cached trivial-return or leaf
            // callees run here; plain/dynamic/frame-creating calls still
            // fall through to the dispatch loop's CALL bypass.
            let a_idx = a as usize;
            if a_idx >= regs.len() {
                return false;
            }
            let (callee_proto_id, status, f_rc_for_leaf) = {
                let callee_value = match desc.callee {
                    CoreValue::Const(idx) => match proto.constants.get(idx as usize) {
                        Some(value) => value,
                        None => return false,
                    },
                    CoreValue::Register(reg) => {
                        match regs.get(reg as usize).and_then(|value| value.as_ref()) {
                            Some(value) => value,
                            None => return false,
                        }
                    }
                };
                let Value::VmFunction(f_rc) = callee_value else {
                    return false;
                };
                let pid = f_rc.proto_id;
                let status = match leaf_status.get(pid) {
                    Some(&status) => status,
                    None => return false,
                };
                if status == 0 || status == 3 {
                    return false;
                }
                if f_rc.interpreter_id != 0 && f_rc.interpreter_id != interp_id {
                    return false;
                }
                (
                    pid,
                    status,
                    if status == 2 || status == 4 {
                        Some(f_rc.clone())
                    } else {
                        None
                    },
                )
            };
            let Some(cp_rc) = callee_protos.get(callee_proto_id) else {
                return false;
            };
            let cp = cp_rc.as_ref();
            let Some(plan) = core_fast_bind_plan(proto, cp, desc) else {
                return false;
            };
            let line = proto.line_for(start_ip) as usize;
            let result = if status == 1 {
                core_fast_try_trivial_return(proto, desc, cp, &plan, regs, line)
            } else if status == 4 {
                let Some(f_rc) = f_rc_for_leaf else {
                    return false;
                };
                core_fast_try_mini_call(
                    proto,
                    desc,
                    cp,
                    &f_rc,
                    &plan,
                    regs,
                    callee_protos,
                    leaf_status,
                    interp_id,
                    line,
                )
            } else {
                let Some(f_rc) = f_rc_for_leaf else {
                    return false;
                };
                core_fast_try_leaf_call(proto, desc, cp, &f_rc, &plan, regs, leaf_regs, line)
            };
            let Some(value) = result else {
                return false;
            };
            regs[a_idx] = if desc.discard {
                Some(Value::None)
            } else {
                Some(value)
            };
            *ip = next;
            true
        }
        _ => false,
    }
}
