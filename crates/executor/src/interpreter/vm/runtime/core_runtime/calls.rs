//! Core CALL / METHOD_CALL execution (descriptor-driven calls and methods).

use super::*;
use crate::interpreter::vm::bytecode::core::{CoreCallDesc, CoreMethodDesc, CoreMethodReceiver, CoreSlotRef, CoreValue};
use crate::interpreter::vm::bytecode::core::COMPACT_CONST_FLAG;
use levitas_core::ops::{arity, MethodFlags};

/// Evaluated positional arguments: the common 0..=8 argument shapes live in
/// an inline array variant (only the slots actually supplied are initialized),
/// and larger calls spill to a heap Vec.
enum CorePositional {
    None,
    One([Value; 1]),
    Two([Value; 2]),
    Three([Value; 3]),
    Four([Value; 4]),
    Five([Value; 5]),
    Six([Value; 6]),
    Seven([Value; 7]),
    Eight([Value; 8]),
    Heap(Vec<Value>),
}

impl CorePositional {
    #[inline]
    fn as_slice(&self) -> &[Value] {
        match self {
            CorePositional::None => &[],
            CorePositional::One(values) => values,
            CorePositional::Two(values) => values,
            CorePositional::Three(values) => values,
            CorePositional::Four(values) => values,
            CorePositional::Five(values) => values,
            CorePositional::Six(values) => values,
            CorePositional::Seven(values) => values,
            CorePositional::Eight(values) => values,
            CorePositional::Heap(values) => values,
        }
    }

    fn into_vec(self) -> Vec<Value> {
        match self {
            CorePositional::Heap(values) => values,
            other => other.as_slice().to_vec(),
        }
    }
}

/// Evaluated core call arguments stored on the stack for the common 0..=8
/// positional / keyword-free case, spilling to a Vec only beyond that.
pub(in crate::interpreter) struct CoreCallArgs {
    positional: CorePositional,
    keywords: Vec<(String, Value)>,
}

impl CoreCallArgs {
    #[inline]
    pub(in crate::interpreter) fn positional(&self) -> &[Value] {
        self.positional.as_slice()
    }

    #[inline]
    pub(in crate::interpreter) fn keywords(&self) -> &[(String, Value)] {
        &self.keywords
    }

    fn into_evaluated(self) -> EvaluatedArgs {
        EvaluatedArgs {
            positional: self.positional.into_vec(),
            keywords: self.keywords,
        }
    }
}


/// Validated metadata-only binding plan for the fast call path. Built
/// before any argument operand is evaluated, so an invalid shape safely
/// falls through to the generic path without double-evaluating args.
#[derive(Clone, Copy)]
pub(in crate::interpreter) struct CoreFastBindPlan {
    bound_len: usize,
    kw_param_indices: [usize; 8],
}

const EMPTY_FAST_BIND_PLAN: CoreFastBindPlan = CoreFastBindPlan {
    bound_len: 0,
    kw_param_indices: [0; 8],
};

pub(in crate::interpreter) fn core_fast_bind_plan(
    proto: &CoreProto,
    cp: &CoreProto,
    desc: &CoreCallDesc,
) -> Option<CoreFastBindPlan> {
    let nparams = cp.params.len();
    if desc.kwargs.is_empty()
        && desc.args.len() == nparams
        && !cp.params.iter().any(|p| p.has_default)
    {
        return Some(EMPTY_FAST_BIND_PLAN);
    }
    let pos_len = desc.args.len();
    let kw_len = desc.kwargs.len();
    let mut kw_param_indices = [0usize; 8];
    if kw_len == 0 {
        let mut required_until = 0usize;
        let mut has_default = false;
        for (i, p) in cp.params.iter().enumerate() {
            if p.has_default {
                has_default = true;
            } else {
                required_until = i + 1;
            }
        }
        if pos_len < required_until || pos_len > nparams {
            return None;
        }
        Some(CoreFastBindPlan {
            bound_len: if has_default { nparams } else { 0 },
            kw_param_indices,
        })
    } else if kw_len <= 8 && nparams <= 64 && pos_len <= 64 {
        if pos_len > nparams {
            return None;
        }
        let mut bound_mask: u64 = 0;
        for i in 0..pos_len {
            bound_mask |= 1u64 << i;
        }
        for (ki, (name_idx, _)) in desc.kwargs.iter().enumerate() {
            let name = proto.names.get(*name_idx as usize)?;
            let param_idx = cp.params.iter().position(|p| p.name == *name)?;
            if param_idx >= 64 || (bound_mask & (1u64 << param_idx)) != 0 {
                return None;
            }
            bound_mask |= 1u64 << param_idx;
            kw_param_indices[ki] = param_idx;
        }
        for (i, p) in cp.params.iter().enumerate() {
            if !p.has_default && (bound_mask & (1u64 << i)) == 0 {
                return None;
            }
        }
        Some(CoreFastBindPlan {
            bound_len: nparams,
            kw_param_indices,
        })
    } else {
        None
    }
}

#[inline(always)]
fn fast_clone_operand(
    proto: &CoreProto,
    regs: &[Option<Value>],
    source: CoreValue,
) -> Option<Value> {
    match source {
        CoreValue::Const(idx) => proto.constants.get(idx as usize).cloned(),
        CoreValue::Register(reg) => regs.get(reg as usize).and_then(|value| value.clone()),
    }
}

#[inline(always)]
fn core_call_arg_error(proto: &CoreProto, arg: CoreValue, line: usize) -> RuntimeError {
    match arg {
        CoreValue::Register(reg) => core_unset_reg_error(proto, reg as u32, line),
        CoreValue::Const(_) => err_kind(line, "value", "internal error: missing constant"),
    }
}

#[inline(always)]
fn core_take_fast_operand(
    proto: &CoreProto,
    caller_regs: &mut [Option<Value>],
    source: CoreValue,
    consume: bool,
) -> Option<Value> {
    if consume {
        fast_take_operand(proto, caller_regs, source)
    } else {
        fast_clone_operand(proto, caller_regs, source)
    }
}

#[allow(clippy::too_many_arguments)]
fn core_fill_fast_args(
    proto: &CoreProto,
    desc: &CoreCallDesc,
    cp: &CoreProto,
    plan: &CoreFastBindPlan,
    caller_regs: &mut [Option<Value>],
    target_regs: &mut [Option<Value>],
    target_bound: &mut [bool],
    line: usize,
    consume: bool,
) -> IResult<()> {
    for (i, arg) in desc.args.iter().enumerate() {
        let Some(value) = core_take_fast_operand(proto, caller_regs, *arg, consume) else {
            return Err(core_call_arg_error(proto, *arg, line));
        };
        let slot = cp.params[i].slot as usize;
        target_regs[slot] = Some(value);
        if i < target_bound.len() {
            target_bound[i] = true;
        }
    }
    for (ki, (_, arg)) in desc.kwargs.iter().enumerate() {
        let Some(value) = core_take_fast_operand(proto, caller_regs, *arg, consume) else {
            return Err(core_call_arg_error(proto, *arg, line));
        };
        let param_idx = plan.kw_param_indices[ki];
        let slot = cp.params[param_idx].slot as usize;
        target_regs[slot] = Some(value);
        if param_idx < target_bound.len() {
            target_bound[param_idx] = true;
        }
    }
    Ok(())
}

fn core_release_temp_arg_slots(
    proto: &CoreProto,
    caller_regs: &mut [Option<Value>],
    desc: &CoreCallDesc,
) {
    for arg in desc.args.iter().chain(desc.kwargs.iter().map(|(_, v)| v)) {
        if let CoreValue::Register(reg) = *arg {
            let reg = reg as usize;
            if reg >= proto.local_count as usize {
                core_release_temp_slot(&mut caller_regs[reg]);
            }
        }
    }
}

const LEAF_INLINE_MAX_REGS: usize = 16;
const LEAF_INLINE_MAX_STEPS: usize = 64;

fn core_leaf_common_ok(proto: &CoreProto) -> bool {
    proto.is_function
        && !proto.is_async
        && proto.entry == 0
        && proto.max_registers.max(proto.local_count) as usize <= LEAF_INLINE_MAX_REGS
        && proto.params.len() <= LEAF_INLINE_MAX_REGS
        && proto.try_states.is_empty()
        && proto.exception_table.is_empty()
        && proto.awaits.is_empty()
        && proto.cleanups.is_empty()
        && proto.finally_descs.is_empty()
        && proto.inline_ranges.is_empty()
        && proto.for_descs.is_empty()
        && proto.raises.is_empty()
}

fn core_trivial_return_proto_ok(proto: &CoreProto) -> bool {
    if !core_leaf_common_ok(proto) || proto.code.len() != 1 {
        return false;
    }
    let word = proto.code[0];
    match CoreOp::from_opcode(word_opcode(word)) {
        Some(CoreOp::ReturnNone) => true,
        Some(CoreOp::Return) => {
            let a = word_a(word);
            proto.params.iter().any(|p| u32::from(p.slot) == a)
        }
        _ => false,
    }
}

fn core_leaf_inline_proto_ok(proto: &CoreProto) -> bool {
    if !core_leaf_common_ok(proto) {
        return false;
    }
    for &word in &proto.code {
        let Some(op) = CoreOp::from_opcode(word_opcode(word)) else {
            return false;
        };
        let allowed = matches!(
            op,
            CoreOp::LoadConst
                | CoreOp::LoadNone
                | CoreOp::LoadTrue
                | CoreOp::LoadFalse
                | CoreOp::LoadLocal
                | CoreOp::StoreLocal
                | CoreOp::LoadCapture
                | CoreOp::ClearTemps
                | CoreOp::MoveReg
                | CoreOp::UnaryNeg
                | CoreOp::UnaryNot
                | CoreOp::UnaryBitNot
                | CoreOp::Add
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
                | CoreOp::Truthy
                | CoreOp::Jump
                | CoreOp::JumpIfFalse
                | CoreOp::JumpIfBound
                | CoreOp::Return
                | CoreOp::ReturnNone
        );
        if !allowed {
            return false;
        }
    }
    true
}

const MINI_MAX_REGS: usize = 8;
const MINI_MAX_DEPTH: u32 = 512;
const MINI_MAX_STEPS: usize = 1024;

fn core_mini_proto_ok(proto: &CoreProto) -> bool {
    if !core_leaf_common_ok(proto)
        || proto.max_registers.max(proto.local_count) as usize > MINI_MAX_REGS
        || proto.params.len() > MINI_MAX_REGS
        || proto.params.iter().any(|p| p.has_default)
        || !proto.capture_sources.is_empty()
        || !proto.capture_names.is_empty()
    {
        return false;
    }
    let mut has_call = false;
    for &word in &proto.code {
        let Some(op) = CoreOp::from_opcode(word_opcode(word)) else {
            return false;
        };
        if op == CoreOp::Call {
            has_call = true;
            continue;
        }
        let allowed = matches!(
            op,
            CoreOp::LoadConst
                | CoreOp::LoadNone
                | CoreOp::LoadTrue
                | CoreOp::LoadFalse
                | CoreOp::LoadLocal
                | CoreOp::StoreLocal
                | CoreOp::ClearTemps
                | CoreOp::MoveReg
                | CoreOp::UnaryNeg
                | CoreOp::UnaryNot
                | CoreOp::UnaryBitNot
                | CoreOp::Add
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
                | CoreOp::Truthy
                | CoreOp::Jump
                | CoreOp::JumpIfFalse
                | CoreOp::JumpIfBound
                | CoreOp::Return
                | CoreOp::ReturnNone
        );
        if !allowed {
            return false;
        }
    }
    has_call
}

#[inline(always)]
fn mini_rk_ref<'a>(
    regs: &'a [Option<Value>],
    proto: &'a CoreProto,
    raw: u32,
) -> Option<&'a Value> {
    if raw & COMPACT_CONST_FLAG != 0 {
        proto.constants.get((raw & 0x7F) as usize)
    } else {
        regs.get(raw as usize).and_then(|v| v.as_ref())
    }
}

#[inline]
fn core_mini_step(
    proto: &CoreProto,
    word: u32,
    regs: &mut [Option<Value>],
    ip: &mut usize,
) -> bool {
    let start_ip = *ip;
    let Some(op) = CoreOp::from_opcode(word_opcode(word)) else {
        return false;
    };
    let a = word_a(word);
    let b = word_b(word);
    let c = word_c(word);
    let next = start_ip + 1;
    match op {
        CoreOp::LoadConst => {
            let (Some(word_const), true) =
                (proto.constants.get(b as usize), (a as usize) < regs.len())
            else {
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
            regs[a as usize] = Some(match op {
                CoreOp::LoadNone => Value::None,
                CoreOp::LoadTrue => Value::Bool(true),
                _ => Value::Bool(false),
            });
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
            if a != b {
                let value = regs[b].clone();
                regs[a] = value;
            }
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
        CoreOp::ClearTemps => {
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
                mini_rk_ref(regs, proto, b),
                mini_rk_ref(regs, proto, c),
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
            regs[a] = Some(Value::Bool(value.truthy()));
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
        _ => false,
    }
}

fn core_mini_run(
    proto: &CoreProto,
    regs: &mut [Option<Value>],
    callee_protos: &[Rc<CoreProto>],
    leaf_status: &[u8],
    interp_id: u64,
    depth: u32,
    depth_exceeded: &mut bool,
) -> Option<Value> {
    if depth >= MINI_MAX_DEPTH {
        *depth_exceeded = true;
        return None;
    }
    let reg_size = regs.len();
    let mut ip = proto.entry as usize;
    let mut steps = 0usize;
    loop {
        if steps >= MINI_MAX_STEPS {
            return None;
        }
        steps += 1;
        let &word = proto.code.get(ip)?;
        let opcode = word_opcode(word);
        if opcode == CoreOp::Return.opcode() {
            let a = word_a(word) as usize;
            return regs.get_mut(a)?.take();
        }
        if opcode == CoreOp::ReturnNone.opcode() {
            return Some(Value::None);
        }
        if opcode == CoreOp::Call.opcode() {
            let desc = proto.calls.get(word_b(word) as usize)?;
            if !desc.kwargs.is_empty() {
                return None;
            }
            let callee_value = match desc.callee {
                CoreValue::Const(idx) => proto.constants.get(idx as usize)?,
                CoreValue::Register(reg) => {
                    regs.get(reg as usize)?.as_ref()?
                }
            };
            let Value::VmFunction(f_rc) = callee_value else {
                return None;
            };
            let f_rc = f_rc.clone();
            let child_id = f_rc.proto_id;
            if leaf_status.get(child_id).copied() != Some(4) {
                return None;
            }
            if f_rc.interpreter_id != 0 && f_rc.interpreter_id != interp_id {
                return None;
            }
            if !f_rc.captures.is_empty() {
                return None;
            }
            let child_proto = callee_protos.get(child_id)?;
            if desc.args.len() != child_proto.params.len()
                || child_proto.params.iter().any(|p| p.has_default)
            {
                return None;
            }
            let child_reg_size =
                child_proto.max_registers.max(child_proto.local_count).max(1) as usize;
            if child_reg_size > MINI_MAX_REGS {
                return None;
            }
            let mut child_regs: [Option<Value>; MINI_MAX_REGS] =
                [const { None }; MINI_MAX_REGS];
            // Bind the function self value before positional parameters so a
            // parameter sharing the function's name shadows it, matching the
            // generic frame builder.
            if let Some(slot) = child_proto.self_slot {
                let slot = slot as usize;
                if slot < child_reg_size {
                    child_regs[slot] = Some(Value::VmFunction(f_rc));
                }
            }
            for (i, arg) in desc.args.iter().enumerate() {
                let Some(value) = fast_take_operand(proto, &mut *regs, *arg) else {
                    return None;
                };
                let slot = child_proto.params[i].slot as usize;
                if slot >= child_reg_size {
                    return None;
                }
                child_regs[slot] = Some(value);
            }
            let result = core_mini_run(
                child_proto,
                &mut child_regs[..child_reg_size],
                callee_protos,
                leaf_status,
                interp_id,
                depth + 1,
                depth_exceeded,
            )?;
            let a_idx = word_a(word) as usize;
            if a_idx >= reg_size {
                return None;
            }
            regs[a_idx] = if desc.discard {
                Some(Value::None)
            } else {
                Some(result)
            };
            ip = ip.wrapping_add(1);
            continue;
        }
        if opcode == CoreOp::Wide.opcode() || CoreOp::from_opcode(opcode).is_none() {
            return None;
        }
        if !core_mini_step(proto, word, regs, &mut ip) {
            return None;
        }
    }
}

/// Run a simple recursive/general-pure function tree entirely inside a
/// compact Rust-stack register window, bypassing VM frames and dispatch.
/// Aborts safely (None) on unsupported ops/calls/errors/depth so the
/// generic frame path re-executes the call identically.
#[allow(clippy::too_many_arguments)]
pub(in crate::interpreter) fn core_fast_try_mini_call(
    caller_proto: &CoreProto,
    desc: &CoreCallDesc,
    cp: &CoreProto,
    f_rc: &Rc<VmFunctionVal>,
    plan: &CoreFastBindPlan,
    caller_regs: &mut [Option<Value>],
    callee_protos: &[Rc<CoreProto>],
    leaf_status: &mut [u8],
    interp_id: u64,
    line: usize,
) -> Option<Value> {
    if plan.bound_len != 0
        || !desc.kwargs.is_empty()
        || desc.args.len() != cp.params.len()
        || !f_rc.captures.is_empty()
    {
        return None;
    }
    let reg_size = cp.max_registers.max(cp.local_count).max(1) as usize;
    if reg_size > MINI_MAX_REGS {
        return None;
    }
    let mut regs: [Option<Value>; MINI_MAX_REGS] = [const { None }; MINI_MAX_REGS];
    let mut target_bound: [bool; 0] = [];
    // Self value first: an argument in the same slot shadows it.
    if let Some(slot) = cp.self_slot {
        let slot = slot as usize;
        if slot < reg_size {
            regs[slot] = Some(Value::VmFunction(f_rc.clone()));
        }
    }
    if core_fill_fast_args(
        caller_proto,
        desc,
        cp,
        plan,
        caller_regs,
        &mut regs[..reg_size],
        &mut target_bound,
        line,
        false,
    )
    .is_err()
    {
        return None;
    }
    let mut depth_exceeded = false;
    let result = core_mini_run(
        cp,
        &mut regs[..reg_size],
        callee_protos,
        leaf_status,
        interp_id,
        0,
        &mut depth_exceeded,
    );
    let Some(result) = result else {
        if depth_exceeded {
            if let Some(slot) = leaf_status.get_mut(f_rc.proto_id) {
                *slot = 3;
            }
        }
        return None;
    };
    core_release_temp_arg_slots(caller_proto, caller_regs, desc);
    Some(result)
}

pub(in crate::interpreter) fn core_fast_try_trivial_return(
    caller_proto: &CoreProto,
    desc: &CoreCallDesc,
    cp: &CoreProto,
    plan: &CoreFastBindPlan,
    caller_regs: &mut [Option<Value>],
    _line: usize,
) -> Option<Value> {
    if desc.args.len() + desc.kwargs.len() > 1 {
        return None;
    }
    let word = *cp.code.first()?;
    let opcode = word_opcode(word);
    if opcode == CoreOp::ReturnNone.opcode() {
        if !desc.args.is_empty() || !desc.kwargs.is_empty() {
            return None;
        }
        return Some(Value::None);
    }
    if opcode != CoreOp::Return.opcode() {
        return None;
    }
    let a = word_a(word);
    let param_idx = cp.params.iter().position(|p| u32::from(p.slot) == a)?;
    let source = if param_idx < desc.args.len() {
        desc.args[param_idx]
    } else {
        let mut source = None;
        for (ki, (_, value)) in desc.kwargs.iter().enumerate() {
            if plan.kw_param_indices[ki] == param_idx {
                source = Some(*value);
                break;
            }
        }
        source?
    };
    let value = fast_take_operand(caller_proto, caller_regs, source)?;
    core_release_temp_arg_slots(caller_proto, caller_regs, desc);
    Some(value)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::interpreter) fn core_fast_try_leaf_call(
    caller_proto: &CoreProto,
    desc: &CoreCallDesc,
    cp: &CoreProto,
    f_rc: &Rc<VmFunctionVal>,
    plan: &CoreFastBindPlan,
    caller_regs: &mut [Option<Value>],
    leaf_regs: &mut [Option<Value>],
    line: usize,
) -> Option<Value> {
    let reg_size = cp.max_registers.max(cp.local_count).max(1) as usize;
    if leaf_regs.len() < reg_size {
        return None;
    }
    let bound_len = plan.bound_len;
    let mut target_bound: [bool; LEAF_INLINE_MAX_REGS] = [false; LEAF_INLINE_MAX_REGS];
    if core_fill_fast_args(
        caller_proto,
        desc,
        cp,
        plan,
        caller_regs,
        &mut leaf_regs[..reg_size],
        &mut target_bound[..bound_len],
        line,
        false,
    )
    .is_err()
    {
        for slot in &mut leaf_regs[..reg_size] {
            *slot = None;
        }
        return None;
    }
    let mut ip = cp.entry as usize;
    let mut steps = 0usize;
    let mut loop_states: [Option<LoopState>; 0] = [];
    let mut global_slots: [Option<Value>; 0] = [];
    let mut no_regs: [Option<Value>; 0] = [];
    let mut no_status: [u8; 0] = [];
    let exec_result: Option<Value> = {
        let mut result: Option<Value> = None;
        loop {
            if steps >= LEAF_INLINE_MAX_STEPS {
                break;
            }
            steps += 1;
            let Some(&word) = cp.code.get(ip) else {
                break;
            };
            let opcode = word_opcode(word);
            if opcode == CoreOp::Return.opcode() {
                let a = word_a(word) as usize;
                if let Some(value) = leaf_regs.get_mut(a).and_then(|slot| slot.take()) {
                    result = Some(value);
                }
                break;
            }
            if opcode == CoreOp::ReturnNone.opcode() {
                result = Some(Value::None);
                break;
            }
            if opcode == CoreOp::Wide.opcode() || CoreOp::from_opcode(opcode).is_none() {
                break;
            }
            if !try_core_fast_step(
                cp,
                word,
                &mut leaf_regs[..reg_size],
                &mut loop_states,
                &f_rc.captures,
                &target_bound[..bound_len],
                &mut global_slots,
                true,
                false,
                &[],
                &mut no_status,
                &mut no_regs,
                0,
                &mut ip,
            ) {
                break;
            }
        }
        for slot in &mut leaf_regs[..reg_size] {
            *slot = None;
        }
        result
    };
    let value = exec_result?;
    core_release_temp_arg_slots(caller_proto, caller_regs, desc);
    Some(value)
}

impl Interpreter {
    fn core_leaf_inline_status(&mut self, proto_id: usize, proto: &CoreProto) -> u8 {
        if self.core_leaf_inline.len() <= proto_id {
            self.core_leaf_inline.resize(proto_id + 1, 0);
        }
        let status = self.core_leaf_inline[proto_id];
        if status != 0 {
            return status;
        }
        let status = if core_trivial_return_proto_ok(proto) {
            1
        } else if core_mini_proto_ok(proto) {
            4
        } else if core_leaf_inline_proto_ok(proto) {
            2
        } else {
            3
        };
        self.core_leaf_inline[proto_id] = status;
        status
    }

    pub(in crate::interpreter) fn core_collect_call_args(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        args: &[CoreValue],
        kwargs: &[(u32, CoreValue)],
        line: usize,
    ) -> IResult<CoreCallArgs> {
        let positional = match args.len() {
            0 => CorePositional::None,
            1 => CorePositional::One([self.core_value_take_operand(fi, proto, &args[0], line)?]),
            2 => {
                let a0 = self.core_value_take_operand(fi, proto, &args[0], line)?;
                let a1 = self.core_value_take_operand(fi, proto, &args[1], line)?;
                CorePositional::Two([a0, a1])
            }
            3 => {
                let a0 = self.core_value_take_operand(fi, proto, &args[0], line)?;
                let a1 = self.core_value_take_operand(fi, proto, &args[1], line)?;
                let a2 = self.core_value_take_operand(fi, proto, &args[2], line)?;
                CorePositional::Three([a0, a1, a2])
            }
            4 => {
                let a0 = self.core_value_take_operand(fi, proto, &args[0], line)?;
                let a1 = self.core_value_take_operand(fi, proto, &args[1], line)?;
                let a2 = self.core_value_take_operand(fi, proto, &args[2], line)?;
                let a3 = self.core_value_take_operand(fi, proto, &args[3], line)?;
                CorePositional::Four([a0, a1, a2, a3])
            }
            5 => {
                let a0 = self.core_value_take_operand(fi, proto, &args[0], line)?;
                let a1 = self.core_value_take_operand(fi, proto, &args[1], line)?;
                let a2 = self.core_value_take_operand(fi, proto, &args[2], line)?;
                let a3 = self.core_value_take_operand(fi, proto, &args[3], line)?;
                let a4 = self.core_value_take_operand(fi, proto, &args[4], line)?;
                CorePositional::Five([a0, a1, a2, a3, a4])
            }
            6 => {
                let a0 = self.core_value_take_operand(fi, proto, &args[0], line)?;
                let a1 = self.core_value_take_operand(fi, proto, &args[1], line)?;
                let a2 = self.core_value_take_operand(fi, proto, &args[2], line)?;
                let a3 = self.core_value_take_operand(fi, proto, &args[3], line)?;
                let a4 = self.core_value_take_operand(fi, proto, &args[4], line)?;
                let a5 = self.core_value_take_operand(fi, proto, &args[5], line)?;
                CorePositional::Six([a0, a1, a2, a3, a4, a5])
            }
            7 => {
                let a0 = self.core_value_take_operand(fi, proto, &args[0], line)?;
                let a1 = self.core_value_take_operand(fi, proto, &args[1], line)?;
                let a2 = self.core_value_take_operand(fi, proto, &args[2], line)?;
                let a3 = self.core_value_take_operand(fi, proto, &args[3], line)?;
                let a4 = self.core_value_take_operand(fi, proto, &args[4], line)?;
                let a5 = self.core_value_take_operand(fi, proto, &args[5], line)?;
                let a6 = self.core_value_take_operand(fi, proto, &args[6], line)?;
                CorePositional::Seven([a0, a1, a2, a3, a4, a5, a6])
            }
            8 => {
                let a0 = self.core_value_take_operand(fi, proto, &args[0], line)?;
                let a1 = self.core_value_take_operand(fi, proto, &args[1], line)?;
                let a2 = self.core_value_take_operand(fi, proto, &args[2], line)?;
                let a3 = self.core_value_take_operand(fi, proto, &args[3], line)?;
                let a4 = self.core_value_take_operand(fi, proto, &args[4], line)?;
                let a5 = self.core_value_take_operand(fi, proto, &args[5], line)?;
                let a6 = self.core_value_take_operand(fi, proto, &args[6], line)?;
                let a7 = self.core_value_take_operand(fi, proto, &args[7], line)?;
                CorePositional::Eight([a0, a1, a2, a3, a4, a5, a6, a7])
            }
            _ => {
                let mut positional = Vec::with_capacity(args.len());
                for arg in args {
                    positional.push(self.core_value_take_operand(fi, proto, arg, line)?);
                }
                CorePositional::Heap(positional)
            }
        };
        let mut keywords = if kwargs.is_empty() {
            Vec::new()
        } else {
            Vec::with_capacity(kwargs.len())
        };
        for (name_idx, value) in kwargs {
            let name = proto
                .names
                .get(*name_idx as usize)
                .cloned()
                .unwrap_or_else(|| "<keyword>".to_string());
            keywords.push((name, self.core_value_take_operand(fi, proto, value, line)?));
        }
        Ok(CoreCallArgs {
            positional,
            keywords,
        })
    }

    pub(in crate::interpreter) fn vm_core_call(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        desc: &CoreCallDesc,
        dest: u32,
        line: usize,
        start_ip: usize,
        next_ip: usize,
    ) -> IResult<()> {
        #[cfg(feature = "vm-counters")]
        {
            self.exec_counters.calls += 1;
        }
        let callee = self.core_value_take_operand(fi, proto, &desc.callee, line)?;
        match callee {
            Value::VmFunction(f_rc) => {
                let proto_id = f_rc.proto_id;
                // Direct recursion / self-calls keep the caller's immutable
                // proto borrowed instead of taking a fresh Rc handle.
                let same_proto = proto_id == self.vm_frames[fi].proto_id;
                let proto_rc = if same_proto {
                    None
                } else {
                    self.vm_core_protos.get(proto_id).cloned()
                };
                let callee_proto: Option<&CoreProto> = if same_proto {
                    Some(proto)
                } else {
                    proto_rc.as_deref()
                };
                let is_async = callee_proto.is_some_and(|p| p.is_async);
                // Fast binding path: validate argument shape from metadata
                // before evaluating any operand. Trivial single-RETURN
                // callees return directly; small straight-line leaf callees
                // run in a reusable local register window; other calls bind
                // straight into the callee frame, skipping CoreCallArgs.
                // Cancellation-active hosts and cross-isolate callees fall
                // through to the generic path for their boundary checks.
                if !is_async
                    && !self.safepoint_checks_active
                    && (f_rc.interpreter_id == 0 || f_rc.interpreter_id == self.id)
                {
                    if let Some(cp) = callee_proto {
                        let status = if proto_id < self.core_leaf_inline.len()
                            && self.core_leaf_inline[proto_id] != 0
                        {
                            self.core_leaf_inline[proto_id]
                        } else {
                            self.core_leaf_inline_status(proto_id, cp)
                        };
                        let simple_positional = desc.kwargs.is_empty()
                            && desc.args.len() == cp.params.len()
                            && !cp.params.iter().any(|p| p.has_default);
                        let plan = if simple_positional {
                            Some(EMPTY_FAST_BIND_PLAN)
                        } else {
                            core_fast_bind_plan(proto, cp, desc)
                        };
                        if let Some(plan) = plan {
                            if status == 1 {
                                let value = {
                                    let caller_regs = &mut self.vm_frames[fi].registers;
                                    core_fast_try_trivial_return(
                                        proto, desc, cp, &plan, caller_regs, line,
                                    )
                                };
                                if let Some(value) = value {
                                    {
                                        let caller = &mut self.vm_frames[fi];
                                        caller.last_ip = start_ip;
                                        caller.ip = next_ip;
                                    }
                                    if desc.discard {
                                        self.reg_set(fi, dest, Value::None);
                                    } else {
                                        self.reg_set(fi, dest, value);
                                    }
                                    return Ok(());
                                }
                            }
                            if status == 4 {
                                let interp_id = self.id;
                                let value = {
                                    let Interpreter {
                                        vm_frames,
                                        vm_core_protos,
                                        core_leaf_inline,
                                        ..
                                    } = self;
                                    let caller_regs = &mut vm_frames[fi].registers;
                                    core_fast_try_mini_call(
                                        proto,
                                        desc,
                                        cp,
                                        &f_rc,
                                        &plan,
                                        caller_regs,
                                        vm_core_protos,
                                        core_leaf_inline,
                                        interp_id,
                                        line,
                                    )
                                };
                                if let Some(value) = value {
                                    {
                                        let caller = &mut self.vm_frames[fi];
                                        caller.last_ip = start_ip;
                                        caller.ip = next_ip;
                                    }
                                    if desc.discard {
                                        self.reg_set(fi, dest, Value::None);
                                    } else {
                                        self.reg_set(fi, dest, value);
                                    }
                                    return Ok(());
                                }
                            }
                            if status == 1 || status == 2 {
                                let value = {
                                    let Interpreter {
                                        vm_frames, leaf_regs, ..
                                    } = self;
                                    let caller_regs = &mut vm_frames[fi].registers;
                                    core_fast_try_leaf_call(
                                        proto, desc, cp, &f_rc, &plan, caller_regs, leaf_regs,
                                        line,
                                    )
                                };
                                if let Some(value) = value {
                                    {
                                        let caller = &mut self.vm_frames[fi];
                                        caller.last_ip = start_ip;
                                        caller.ip = next_ip;
                                    }
                                    if desc.discard {
                                        self.reg_set(fi, dest, Value::None);
                                    } else {
                                        self.reg_set(fi, dest, value);
                                    }
                                    return Ok(());
                                }
                            }
                            if self.vm_frames.len() >= VM_MAX_CALL_DEPTH {
                                return Err(recursion_depth_error(line));
                            }
                            let reg_size = cp.max_registers.max(cp.local_count).max(1) as usize;
                            let try_count = if cp.try_states.is_empty() {
                                0
                            } else {
                                cp.try_states
                                    .iter()
                                    .map(|s| s.id as usize + 1)
                                    .max()
                                    .unwrap_or(cp.try_states.len())
                                    .max(cp.try_states.len())
                            };
                            let module_id = f_rc.module_id;
                            let self_slot = cp.self_slot;
                            let mut frame = self.vm_alloc_frame(
                                proto_id,
                                module_id,
                                reg_size,
                                plan.bound_len,
                                try_count,
                                f_rc.captures.clone(),
                                Some(dest as u16),
                                line,
                                false,
                            );
                            frame.discard_return = desc.discard;
                            // Bind self before arguments: a same-named
                            // parameter occupies the same slot and shadows
                            // the function self value.
                            if let Some(slot) = self_slot {
                                let slot = slot as usize;
                                if slot < frame.registers.len() {
                                    frame.registers[slot] = Some(Value::VmFunction(f_rc));
                                }
                            }
                            let fill_err = if simple_positional {
                                let caller_regs = &mut self.vm_frames[fi].registers;
                                let mut fill_err: Option<RuntimeError> = None;
                                for (i, arg) in desc.args.iter().enumerate() {
                                    let Some(value) =
                                        fast_take_operand(proto, caller_regs, *arg)
                                    else {
                                        fill_err = Some(core_call_arg_error(proto, *arg, line));
                                        break;
                                    };
                                    let slot = cp.params[i].slot as usize;
                                    frame.registers[slot] = Some(value);
                                }
                                fill_err
                            } else {
                                let caller_regs = &mut self.vm_frames[fi].registers;
                                core_fill_fast_args(
                                    proto,
                                    desc,
                                    cp,
                                    &plan,
                                    caller_regs,
                                    &mut frame.registers,
                                    &mut frame.bound_params,
                                    line,
                                    true,
                                )
                                .err()
                            };
                            if let Some(err) = fill_err {
                                self.vm_recycle_frame(frame);
                                return Err(err);
                            }
                            {
                                let caller = &mut self.vm_frames[fi];
                                caller.last_ip = start_ip;
                                caller.ip = next_ip;
                            }
                            self.vm_frames.push(frame);
                            return Ok(());
                        }
                    }
                }
                let args =
                    self.core_collect_call_args(fi, proto, &desc.args, &desc.kwargs, line)?;
                if !is_async && self.safepoint_checks_active {
                    self.vm_check_safepoint(line)?;
                }
                if f_rc.interpreter_id != 0 && f_rc.interpreter_id != self.id {
                    return Err(err_kind(
                        line,
                        "host",
                        "cannot call function from a different interpreter",
                    ));
                }
                if is_async {
                    let frame = self.vm_build_core_callee_frame(
                        &f_rc,
                        args.positional(),
                        args.keywords(),
                        line,
                        None,
                        false,
                    )?;
                    let task = self.vm_make_task(TaskKind::VmFrame(frame), false);
                    if desc.discard {
                        self.reg_set(fi, dest, Value::None);
                        drop(task);
                    } else {
                        self.reg_set(fi, dest, task);
                    }
                } else {
                    let mut frame = self.vm_build_core_callee_frame(
                        &f_rc,
                        args.positional(),
                        args.keywords(),
                        line,
                        Some(dest as u16),
                        false,
                    )?;
                    frame.discard_return = desc.discard;
                    self.vm_frames[fi].last_ip = start_ip;
                    self.vm_frames[fi].ip = next_ip;
                    self.vm_frames.push(frame);
                }
            }
            other => {
                let args =
                    self.core_collect_call_args(fi, proto, &desc.args, &desc.kwargs, line)?;
                match &other {
                    Value::BuiltinRef(_) | Value::Builtin(_) if args.keywords().is_empty() => {
                        let name: &str = match &other {
                            Value::BuiltinRef(n) => n,
                            Value::Builtin(n) => n.as_str(),
                            _ => unreachable!(),
                        };
                        let result = call_builtin_on_stdio(
                            &mut self.stdio,
                            name,
                            args.positional(),
                            line,
                            &self.script_args,
                        )?;
                        if desc.discard {
                            self.reg_set(fi, dest, Value::None);
                        } else {
                            self.reg_set(fi, dest, result);
                        }
                    }
                    Value::NativeFunction(nf) if args.keywords().is_empty() => {
                        let result = self.call_native_function_slice(nf, args.positional(), line)?;
                        if desc.discard {
                            self.reg_set(fi, dest, Value::None);
                        } else {
                            self.reg_set(fi, dest, result);
                        }
                    }
                    _ => {
                        let result =
                            self.call_value_with_args(&other, args.into_evaluated(), line)?;
                        if desc.discard {
                            self.reg_set(fi, dest, Value::None);
                        } else {
                            self.reg_set(fi, dest, result);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn core_method_receiver_classify(
        &self,
        receiver: &Value,
        id: levitas_core::ops::MethodId,
    ) -> (bool, bool, bool, bool, bool) {
        (
            matches!(receiver, Value::Module(_)),
            matches!(receiver, Value::Host(_)),
            matches!(receiver, Value::Channel(_)),
            matches!(receiver, Value::Cell(_)),
            id.is_receiver_mutating(receiver),
        )
    }

    pub(in crate::interpreter) fn vm_core_method_call(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        desc: &CoreMethodDesc,
        dest: u32,
        line: usize,
    ) -> IResult<()> {
        #[cfg(feature = "vm-counters")]
        {
            self.exec_counters.method_calls += 1;
        }
        let method = proto
            .names
            .get(desc.method as usize)
            .map(|s| s.as_str())
            .unwrap_or("");
        let id = desc.method_id;
        let flags = desc.method_flags;
        let args = self.core_collect_call_args(fi, proto, &desc.args, &desc.kwargs, line)?;
        if flags.contains(MethodFlags::SORT) {
            return self.vm_core_sort_call(fi, proto, desc, args, dest, line);
        }
        let is_copy = flags.contains(MethodFlags::COPY);
        match &desc.receiver {
            CoreMethodReceiver::Value(value) => {
                let receiver_value = self.core_value_take_operand(fi, proto, value, line)?;
                let (is_module, is_host, is_channel, is_cell, mutating) =
                    self.core_method_receiver_classify(&receiver_value, id);
                if !is_copy && is_module {
                    let out = self.vm_call_module_export_args(
                        &receiver_value,
                        method,
                        args.positional(),
                        args.keywords(),
                        line,
                    )?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                if is_cell {
                    self.register_cell_value(&receiver_value);
                }
                if !args.keywords().is_empty() {
                    return Err(err_kind(
                        line,
                        "arity",
                        format!("{}() does not accept keyword arguments", method),
                    ));
                }
                if !is_copy && is_host {
                    let out = self.dispatch_host_method(
                        &receiver_value,
                        method,
                        args.positional(),
                        line,
                    )?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                if !is_copy && is_channel {
                    let out = self.vm_channel_method(
                        &receiver_value,
                        id,
                        method,
                        args.positional(),
                        line,
                    )?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                if mutating {
                    let mut owned = receiver_value;
                    let out = call_method_on_value_id(
                        &mut owned,
                        id,
                        method,
                        args.positional(),
                        line,
                    )?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                let out = call_method_on_value_readonly(
                    &receiver_value,
                    id,
                    method,
                    args.positional(),
                    line,
                )?;
                self.reg_set(fi, dest, out);
                Ok(())
            }
            CoreMethodReceiver::Place(place) => {
                // Direct local receiver with no index/attr segments: borrow
                // the register slot for the common string/container method
                // paths instead of cloning the receiver twice through
                // CoreRootInfo and core_read_place.
                if place.segments.is_empty() {
                    if let CoreSlotRef::Local(slot) = place.root {
                        let slot = slot as usize;
                        enum LocalDispatch {
                            ReadOnly,
                            Mutating,
                            Fallthrough,
                        }
                        let dispatch = {
                            let regs = &self.vm_frames[fi].registers;
                            let Some(Some(value)) = regs.get(slot) else {
                                let name = proto
                                    .local_names
                                    .get(slot)
                                    .map(String::as_str)
                                    .unwrap_or("<local>");
                                return Err(uninitialized_error(line, name));
                            };
                            let by_value = is_copy
                                || matches!(value, Value::EnumType(_) | Value::EnumValue(_));
                            if by_value
                                || matches!(
                                    value,
                                    Value::Cell(_)
                                        | Value::Module(_)
                                        | Value::Host(_)
                                        | Value::Channel(_)
                                )
                            {
                                LocalDispatch::Fallthrough
                            } else if !args.keywords().is_empty() {
                                return Err(err_kind(
                                    line,
                                    "arity",
                                    format!("{}() does not accept keyword arguments", method),
                                ));
                            } else if id.is_receiver_mutating(value) {
                                LocalDispatch::Mutating
                            } else {
                                LocalDispatch::ReadOnly
                            }
                        };
                        match dispatch {
                            LocalDispatch::Fallthrough => {}
                            LocalDispatch::ReadOnly => {
                                let out = {
                                    let regs = &self.vm_frames[fi].registers;
                                    let value = regs[slot].as_ref().expect("checked present");
                                    call_method_on_value_readonly(
                                        value,
                                        id,
                                        method,
                                        args.positional(),
                                        line,
                                    )?
                                };
                                self.reg_set(fi, dest, out);
                                return Ok(());
                            }
                            LocalDispatch::Mutating => {
                                let out = {
                                    let regs = &mut self.vm_frames[fi].registers;
                                    let value = regs[slot].as_mut().expect("checked present");
                                    call_method_on_value_id(
                                        value,
                                        id,
                                        method,
                                        args.positional(),
                                        line,
                                    )?
                                };
                                self.reg_set(fi, dest, out);
                                return Ok(());
                            }
                        }
                    }
                }
                let mut info = self.core_root_info(fi, proto, &place.root);
                let root_name = info.name;
                let is_enum = matches!(
                    info.value,
                    Some(Value::EnumType(_)) | Some(Value::EnumValue(_))
                );
                let by_value = flags.contains(MethodFlags::COPY) || is_enum;
                let segments = self.core_place_seg_views(fi, proto, place, line)?;
                let empty_segments = segments.is_empty();
                if by_value {
                    let mut owned = if empty_segments {
                        match info.value.take() {
                            Some(value) => value,
                            None => self.core_read_place(fi, proto, &info, &segments, line)?,
                        }
                    } else {
                        self.core_read_place(fi, proto, &info, &segments, line)?
                    };
                    if matches!(owned, Value::Cell(_)) {
                        self.register_cell_value(&owned);
                    }
                    if !args.keywords().is_empty() {
                        return Err(err_kind(
                            line,
                            "arity",
                            format!("{}() does not accept keyword arguments", method),
                        ));
                    }
                    let out = call_method_on_value_id(
                        &mut owned,
                        id,
                        method,
                        args.positional(),
                        line,
                    )?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                let kind = info.kind;
                if kind == RootKind::BuiltinOnly && flags.contains(MethodFlags::MUTATING_NAME) {
                    let name = self.core_root_name(fi, proto, root_name);
                    return Err(err_kind(
                        line,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    ));
                }
                let receiver_value = if empty_segments {
                    match info.value.take() {
                        Some(value) => value,
                        None => self.core_read_place(fi, proto, &info, &segments, line)?,
                    }
                } else {
                    self.core_read_place(fi, proto, &info, &segments, line)?
                };
                if matches!(receiver_value, Value::Cell(_)) {
                    self.register_cell_value(&receiver_value);
                }
                if matches!(receiver_value, Value::Module(_)) {
                    let out = if let Some(slot) = desc.export {
                        self.vm_call_module_export_slot_args(
                            &receiver_value,
                            slot,
                            method,
                            args.positional(),
                            args.keywords(),
                            line,
                        )?
                    } else {
                        self.vm_call_module_export_args(
                            &receiver_value,
                            method,
                            args.positional(),
                            args.keywords(),
                            line,
                        )?
                    };
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                if !args.keywords().is_empty() {
                    return Err(err_kind(
                        line,
                        "arity",
                        format!("{}() does not accept keyword arguments", method),
                    ));
                }
                if matches!(receiver_value, Value::Host(_)) {
                    let out = self.dispatch_host_method(
                        &receiver_value,
                        method,
                        args.positional(),
                        line,
                    )?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                if !flags.contains(MethodFlags::COPY) && matches!(receiver_value, Value::Channel(_)) {
                    let out = self.vm_channel_method(
                        &receiver_value,
                        id,
                        method,
                        args.positional(),
                        line,
                    )?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                if !id.is_receiver_mutating(&receiver_value) {
                    let out = call_method_on_value_readonly(
                        &receiver_value,
                        id,
                        method,
                        args.positional(),
                        line,
                    )?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                if let Some(Value::Module(mv)) = &info.value {
                    if let Some(SegView::Key(k)) = segments.first() {
                        return Err(err_kind(
                            line,
                            "immutable",
                            format!(
                                "module '{}' is read-only: cannot mutate '.{}'",
                                mv.display, k
                            ),
                        ));
                    }
                }
                let meta_root = info.meta();
                drop(info);
                drop(receiver_value);
                match kind {
                    RootKind::Captured => {
                        let name = self.core_root_name(fi, proto, root_name);
                        Err(captured_mutation_error(line, &name))
                    }
                    RootKind::Imported => {
                        let name = self.core_root_name(fi, proto, root_name);
                        Err(err_kind(
                            line,
                            "immutable",
                            format!("cannot mutate imported binding '{}' (read-only)", name),
                        ))
                    }
                    RootKind::Local | RootKind::Global => {
                        let root = place.root;
                        let out = self.core_mutate_root(
                            fi,
                            proto,
                            &root,
                            meta_root,
                            line,
                            |_interp, root_value| {
                                let mut target: &mut Value = root_value;
                                for i in 0..segments.len() {
                                    target = descend_mut(
                                        target,
                                        segments.get(i).seg_ref(),
                                        line,
                                    )?;
                                }
                                call_method_on_value_id(
                                    target,
                                    id,
                                    method,
                                    args.positional(),
                                    line,
                                )
                            },
                        )?;
                        self.reg_set(fi, dest, out);
                        Ok(())
                    }
                    RootKind::LocalUninitialized | RootKind::CapturedUninitialized => {
                        let name = self.core_root_name(fi, proto, root_name);
                        Err(uninitialized_error(line, &name))
                    }
                    RootKind::BuiltinOnly | RootKind::Undefined => {
                        let name = self.core_root_name(fi, proto, root_name);
                        Err(err_kind(
                            line,
                            "undefined",
                            format!("undefined variable '{}'", name),
                        ))
                    }
                }
            }
        }
    }

    fn vm_core_sort_call(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        desc: &CoreMethodDesc,
        args: CoreCallArgs,
        dest: u32,
        line: usize,
    ) -> IResult<()> {
        let method = "sort";
        match &desc.receiver {
            CoreMethodReceiver::Place(place) => {
                let info = self.core_root_info(fi, proto, &place.root);
                let root_name = info.name;
                let segments = self.core_place_seg_views(fi, proto, place, line)?;
                if info.kind == RootKind::BuiltinOnly {
                    let name = self.core_root_name(fi, proto, root_name);
                    return Err(err_kind(
                        line,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    ));
                }
                let base = self.core_read_place(fi, proto, &info, &segments, line)?;
                if matches!(base, Value::Module(_)) {
                    let out = self
                        .vm_call_module_export(&base, "sort", args.into_evaluated(), line)?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                if !args.keywords().is_empty() {
                    return Err(err_kind(line, "arity", "sort() does not accept keyword arguments"));
                }
                if matches!(base, Value::Host(_)) {
                    let out = self.dispatch_host_method(&base, method, args.positional(), line)?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                arity("sort()", args.positional(), &[0, 1], line)?;
                if !matches!(&base, Value::List(_)) {
                    return Err(err_kind(
                        line,
                        "type",
                        format!("sort() must be called on a list, got {}", base.type_name()),
                    ));
                }
                if let Some(Value::Module(mv)) = &info.value {
                    if let Some(SegView::Key(k)) = segments.first() {
                        return Err(err_kind(
                            line,
                            "immutable",
                            format!(
                                "module '{}' is read-only: cannot mutate '.{}'",
                                mv.display, k
                            ),
                        ));
                    }
                }
                if info.kind == RootKind::Imported {
                    let name = self.core_root_name(fi, proto, root_name);
                    return Err(err_kind(
                        line,
                        "immutable",
                        format!("cannot mutate imported binding '{}' (read-only)", name),
                    ));
                }
                if info.kind == RootKind::Captured {
                    let name = self.core_root_name(fi, proto, root_name);
                    return Err(captured_mutation_error(line, &name));
                }
                let meta_root = info.meta();
                let sorted = match &base {
                    Value::List(items) => self.sorted_items(items, args.positional(), line)?,
                    _ => unreachable!("checked list receiver"),
                };
                drop(base);
                drop(info);
                let root = place.root;
                self.core_mutate_root(fi, proto, &root, meta_root, line, |_interp, root_value| {
                    let mut target: &mut Value = root_value;
                    for i in 0..segments.len() {
                        target = descend_mut(target, segments.get(i).seg_ref(), line)?;
                    }
                    if matches!(target, Value::List(_)) {
                        *target = Value::List(Rc::new(sorted));
                        Ok(())
                    } else {
                        Err(err_kind(
                            line,
                            "type",
                            format!("expected list, got {}", target.type_name()),
                        ))
                    }
                })?;
                self.reg_set(fi, dest, Value::None);
                Ok(())
            }
            CoreMethodReceiver::Value(value) => {
                let base = self.core_value_take_operand(fi, proto, value, line)?;
                if matches!(base, Value::Module(_)) {
                    let out = self
                        .vm_call_module_export(&base, "sort", args.into_evaluated(), line)?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                if !args.keywords().is_empty() {
                    return Err(err_kind(line, "arity", "sort() does not accept keyword arguments"));
                }
                if matches!(base, Value::Host(_)) {
                    let out = self.dispatch_host_method(&base, method, args.positional(), line)?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
                }
                arity("sort()", args.positional(), &[0, 1], line)?;
                let sorted = match &base {
                    Value::List(items) => self.sorted_items(items, args.positional(), line)?,
                    other => {
                        return Err(err_kind(
                            line,
                            "type",
                            format!("sort() must be called on a list, got {}", other.type_name()),
                        ))
                    }
                };
                drop(sorted);
                self.reg_set(fi, dest, Value::None);
                Ok(())
            }
        }
    }
}