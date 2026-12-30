//! Core bytecode runtime (73-op core ISA, IR.md "Core bytecode ISA").
//!
//! Executes immutable `CoreProto` programs encoded by
//! `bytecode::core::encode_lir`. This is the sole execution engine:
//! `VmFunctionVal::proto_id` indexes the interpreter's core proto table, and
//! immutable core protos are shared across isolates through
//! `SharedCoreProto` snapshots.
//!
//! Integration notes:
//! * `AWAIT` suspends/resumes through the scheduler frame save/restore;
//!   `CoreAwaitMeta::spilled_slots` is retained as metadata, while the whole
//!   frame is saved.
//! * `DISPATCH_FINALLY`/try-state operations are implemented for hand-built
//!   core/LIR programs; the committed SSA pipeline currently expands finally
//!   into explicit CFG paths.

use super::*;
use crate::interpreter::vm::bytecode::core::{
    CoreAssignDesc, CoreBindingTarget, CoreCaptureSource, CoreConstructDesc, CoreConstructHead,
    CoreExceptionHandler, CoreFormatPart, CorePattern, CorePatternHeadRoot, CorePlace,
    CorePlaceSegment, CoreProto, CoreTypeTestDesc, CoreValue,
};
use crate::interpreter::vm::bytecode::core_isa::CoreOp;
use crate::interpreter::vm::bytecode::core::{
    canonical_compact_operand, operand_const_index, operand_is_const, sign_extend_16,
    sign_extend_24, wide_reserved_bits, wide_slot, word_a, word_b, word_c, word_opcode,
    WIDE_OPCODE,
};
use levitas_core::ops::apply_binary;
use levitas_core::value::{validate_map_key, Captures, EnumTypeVal, Value};
use std::rc::Rc;

mod calls;
mod compile;
mod construct;
mod decode;
mod exec;
mod fast;
mod frames;
mod places;

pub(in crate::interpreter) use fast::{
    fast_binary_value, fast_take_operand, fast_unary_value, try_core_fast_step,
};
pub(in crate::interpreter) use calls::{
    core_fast_bind_plan, core_fast_try_leaf_call, core_fast_try_mini_call,
    core_fast_try_trivial_return,
};

use decode::{decode_core_instruction, CoreInst};
pub(in crate::interpreter) const VM_MAX_CALL_DEPTH: usize = 1024;

#[cold]
pub(in crate::interpreter) fn recursion_depth_error(line: usize) -> RuntimeError {
    err_kind(line, "stack", "recursion depth exceeded")
}

pub(in crate::interpreter) use exec::CoreDispatch;
use super::construct::{
    cannot_construct_record, enum_has_no_variant, enum_type_requires_variant,
    record_type_has_no_variants, variant_has_no_field,
};
/// True for values in the IR's `Scalar` ownership class. Scalar SSA values
/// are freely copyable and may be shared by multiple operands, unlike linear
/// `Owned`/`SharedHandle` temporaries that are consumed by move.
#[inline]
pub(in crate::interpreter) fn core_scalar_value(value: &Value) -> bool {
    matches!(
        value,
        Value::None
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Builtin(_)
            | Value::BuiltinRef(_)
            | Value::EnumType(_)
            | Value::RecordType(_)
    )
}

/// Consume a temporary-register operand slot. Linear values are moved out
/// (`take`), while scalar values are cloned and left in the slot so shared
/// scalar SSA operands remain readable by subsequent uses.
#[inline]
pub(in crate::interpreter) fn core_take_temp_slot(slot: &mut Option<Value>) -> Option<Value> {
    match slot {
        Some(value) if core_scalar_value(value) => Some(value.clone()),
        _ => slot.take(),
    }
}

/// Release a temporary-register slot after a borrowed read: linear values are
/// taken/dropped, while shared scalar slots are preserved.
#[inline]
pub(in crate::interpreter) fn core_release_temp_slot(slot: &mut Option<Value>) {
    if matches!(slot, Some(value) if !core_scalar_value(value)) {
        *slot = None;
    }
}

/// Unset-register diagnostic: local slots report the uninitialized-local
/// error; temporaries report the internal register invariant error.
#[cold]
pub(in crate::interpreter) fn core_unset_reg_error(
    proto: &CoreProto,
    reg: u32,
    line: usize,
) -> RuntimeError {
    let idx = reg as usize;
    if idx < proto.local_count as usize {
        uninitialized_error(
            line,
            proto.local_names.get(idx).map(|s| s.as_str()).unwrap_or("<local>"),
        )
    } else {
        err_kind(line, "value", "internal error: unset VM register")
    }
}

pub(in crate::interpreter) fn core_const<'a>(
    proto: &'a CoreProto,
    idx: u32,
    line: usize,
) -> IResult<&'a Value> {
    proto
        .constants
        .get(idx as usize)
        .ok_or_else(|| err_kind(line, "value", "internal error: missing constant"))
}

/// Borrowed operand read for binary RK operands: a constant-pool entry or a
/// frame register. Never clones; callers compute the result before writing.
#[inline]
pub(in crate::interpreter) fn core_operand_ref<'a>(
    regs: &'a [Option<Value>],
    proto: &'a CoreProto,
    operand: u32,
    line: usize,
) -> IResult<&'a Value> {
    if operand_is_const(operand) {
        core_const(proto, operand_const_index(operand), line)
    } else {
        regs.get(operand as usize)
            .and_then(|v| v.as_ref())
            .ok_or_else(|| core_unset_reg_error(proto, operand, line))
    }
}

/// Borrowed descriptor operand read: a constant-pool entry or a frame
/// register. Never clones; call sites compute their result before writing
/// through the mutable interpreter handle.
#[inline]
pub(in crate::interpreter) fn core_value_ref<'a>(
    proto: &'a CoreProto,
    regs: &'a [Option<Value>],
    value: CoreValue,
    line: usize,
) -> IResult<&'a Value> {
    match value {
        CoreValue::Register(reg) => regs
            .get(reg as usize)
            .and_then(|v| v.as_ref())
            .ok_or_else(|| core_unset_reg_error(proto, reg as u32, line)),
        CoreValue::Const(idx) => core_const(proto, idx, line),
    }
}

/// Validate a descriptor operand against a borrowed register slice, with the
/// same diagnostics and source order as `core_check_value`.
#[inline]
pub(in crate::interpreter) fn core_check_value_regs(
    proto: &CoreProto,
    regs: &[Option<Value>],
    value: CoreValue,
    line: usize,
) -> IResult<()> {
    match value {
        CoreValue::Register(reg) => {
            if regs.get(reg as usize).and_then(|v| v.as_ref()).is_some() {
                Ok(())
            } else {
                Err(core_unset_reg_error(proto, reg as u32, line))
            }
        }
        CoreValue::Const(idx) => {
            if proto.constants.get(idx as usize).is_some() {
                Ok(())
            } else {
                Err(err_kind(line, "value", "internal error: missing constant"))
            }
        }
    }
}

/// Resolve a descriptor value as an owned clone using a register slice
/// directly, matching `core_value_clone` diagnostics.
#[inline]
pub(in crate::interpreter) fn core_clone_value_operand_regs(
    proto: &CoreProto,
    regs: &[Option<Value>],
    value: CoreValue,
    line: usize,
) -> IResult<Value> {
    match value {
        CoreValue::Register(reg) => regs
            .get(reg as usize)
            .and_then(|v| v.clone())
            .ok_or_else(|| core_unset_reg_error(proto, reg as u32, line)),
        CoreValue::Const(idx) => core_const(proto, idx, line).cloned(),
    }
}

/// Resolve a consumed descriptor operand using a register slice directly:
/// temporaries move (scalar values clone so shared SSA operands stay
/// readable), locals and constants clone. Matches `core_value_take_operand`.
#[inline]
pub(in crate::interpreter) fn core_take_value_operand_regs(
    proto: &CoreProto,
    regs: &mut [Option<Value>],
    value: CoreValue,
    line: usize,
) -> IResult<Value> {
    match value {
        CoreValue::Register(reg) => {
            if (reg as usize) >= proto.local_count as usize {
                match regs.get_mut(reg as usize).and_then(core_take_temp_slot) {
                    Some(v) => Ok(v),
                    None => Err(core_unset_reg_error(proto, reg as u32, line)),
                }
            } else {
                regs.get(reg as usize)
                    .and_then(|v| v.clone())
                    .ok_or_else(|| core_unset_reg_error(proto, reg as u32, line))
            }
        }
        CoreValue::Const(idx) => core_const(proto, idx, line).cloned(),
    }
}

impl Interpreter {
    /// Checked borrowed register read for core frames using the core proto's
    /// local-name table for unset local diagnostics.
    #[inline]
    pub(in crate::interpreter) fn core_reg_get_line0(
        &self,
        fi: usize,
        reg: u32,
    ) -> IResult<Value> {
        self.vm_frames[fi]
            .registers
            .get(reg as usize)
            .and_then(|v| v.clone())
            .ok_or_else(|| err_kind(0, "value", "internal error: read of unset VM register"))
    }

    #[inline]
    pub(in crate::interpreter) fn core_reg_get_named(
        &self,
        fi: usize,
        proto: &CoreProto,
        reg: u32,
        line: usize,
    ) -> IResult<Value> {
        self.vm_frames[fi]
            .registers
            .get(reg as usize)
            .and_then(|v| v.clone())
            .ok_or_else(|| core_unset_reg_error(proto, reg, line))
    }

    /// Resolve a descriptor value as an owned clone (never consumes a temp).
    #[inline]
    pub(in crate::interpreter) fn core_value_clone(
        &self,
        fi: usize,
        proto: &CoreProto,
        value: &CoreValue,
        line: usize,
    ) -> IResult<Value> {
        match value {
            CoreValue::Register(reg) => self.core_reg_get_named(fi, proto, *reg as u32, line),
            CoreValue::Const(idx) => core_const(proto, *idx, line).cloned(),
        }
    }

    /// Resolve a consumed descriptor operand: a temporary register
    /// (`reg >= local_count`) is taken (ownership transfer), while a lexical
    /// local/parameter slot or constant is cloned, preserving the
    /// fallback-temp discipline.
    #[inline]
    pub(in crate::interpreter) fn core_value_take_operand(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        value: &CoreValue,
        line: usize,
    ) -> IResult<Value> {
        match value {
            CoreValue::Register(reg) => {
                if (*reg as usize) >= proto.local_count as usize {
                    match self.vm_frames[fi]
                        .registers
                        .get_mut(*reg as usize)
                        .and_then(core_take_temp_slot)
                    {
                        Some(v) => Ok(v),
                        None => Err(core_unset_reg_error(proto, *reg as u32, line)),
                    }
                } else {
                    self.core_reg_get_named(fi, proto, *reg as u32, line)
                }
            }
            CoreValue::Const(idx) => core_const(proto, *idx, line).cloned(),
        }
    }

    #[inline]
    pub(in crate::interpreter) fn core_is_async_function(&self, f: &Rc<VmFunctionVal>) -> bool {
        self.vm_core_protos
            .get(f.proto_id)
            .map(|p| p.is_async)
            .unwrap_or(false)
    }

    /// Non-local flow escaping a frame pops/recycles the frame and reports
    /// the same diagnostics/line policy.
    pub(in crate::interpreter) fn vm_core_flow_error(
        &mut self,
        flow: VmFlow,
        exit_line: usize,
        proto: &CoreProto,
    ) -> RuntimeError {
        let frame = self.vm_frames.pop().expect("active frame");
        let msg = match flow {
            VmFlow::Break => "'break' outside a loop",
            VmFlow::Continue => "'continue' outside a loop",
            VmFlow::Return => "'return' outside a function",
        };
        let line = if frame.return_reg.is_some() || frame.is_external_root {
            frame.call_line
        } else if proto.flow_line_zero {
            0
        } else {
            exit_line
        };
        self.vm_recycle_frame(frame);
        err_kind(line, "value", msg)
    }
}
