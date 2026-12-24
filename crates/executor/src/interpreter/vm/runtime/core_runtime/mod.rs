//! Core bytecode runtime (73-op core ISA, IR.md §"Core bytecode ISA").
//!
//! Executes immutable `CoreProto` programs encoded by
//! `bytecode::core::encode_lir`. Legacy `Proto`/`OP_*`/compiler/runtime
//! behavior is kept intact; core frames are marked with `Frame::is_core` and
//! use a disjoint core proto table so both engines can coexist on the same
//! interpreter stack (for example a core script importing a legacy module or
//! calling native/builtin helpers).
//!
//! Integration limits for this step:
//! * The engine is opt-in through the experimental `run_core*` entry points;
//!   legacy `vm_run_repl`/`vm_run_stmts`/compiler/runtime remain the default.
//! * Core closures are interpreter-local: their `VmFunctionVal::proto_id` uses
//!   the tagged core id space and is not part of `SharedProto` isolate
//!   program sharing or transfer snapshots yet.
//! * `AWAIT` suspends/resumes through the existing scheduler frame save/restore;
//!   `CoreAwaitMeta::spilled_slots` is retained as metadata, while the whole
//!   frame is saved.
//! * `DISPATCH_FINALLY`/try-state operations are implemented for hand-built
//!   core/LIR programs; the committed SSA pipeline currently expands finally
//!   into explicit CFG paths.

#![allow(dead_code, unused_imports)]

use super::*;
use crate::interpreter::vm::bytecode::core::{
    CoreAssignDesc, CoreAttrDesc, CoreAwaitMeta, CoreBindingTarget, CoreCaptureSource,
    CoreCleanupPoint, CoreConstructDesc, CoreConstructHead, CoreExceptionHandler, CoreFinallyDesc,
    CoreFinallyOuter, CoreForDesc, CoreFormatDesc, CoreFormatPart, CoreHandlerAction,
    CoreInlineCleanupRange, CoreListDesc, CoreMapDesc, CoreMethodDesc, CoreMethodReceiver,
    CoreParamMeta, CorePattern, CorePatternHeadRoot, CorePlace, CorePlaceSegment, CoreProto,
    CoreRaiseDesc, CoreSliceDesc, CoreSlotRef, CoreTryState, CoreValue, CoreVariantHeadDesc,
};
use crate::interpreter::vm::bytecode::core_isa::CoreOp;
use crate::interpreter::vm::bytecode::core::{
    sign_extend_16, sign_extend_24, wide_reserved_bits, wide_slot, word_a, word_b, word_c,
    word_opcode, WIDE_OPCODE,
};
use levitas_core::ops::{apply_binary, apply_unary, index_slice, index_value, BinaryOp, UnaryOp};
use levitas_core::value::{validate_map_key, Captures, EnumTypeVal, Value};
use std::rc::Rc;

mod calls;
mod compile;
mod construct;
mod decode;
mod exec;
mod frames;
mod places;

use decode::{decode_core_instruction, CoreInst};
pub(in crate::interpreter) use exec::CoreDispatch;
use super::construct::{
    cannot_construct_record, enum_has_no_variant, enum_type_requires_variant,
    record_type_has_no_variants, variant_has_no_field,
};
use super::enum_plans::resolve_construct_plan;

#[cfg(test)]
mod tests;

/// Tag bit set on `VmFunctionVal::proto_id` for functions whose code lives in
/// `Interpreter::vm_core_protos`. Legacy proto ids are dense indices far below
/// this bit; the low bits carry the core proto id.
pub(in crate::interpreter) const CORE_PROTO_TAG: usize = 1 << 30;

#[inline]
pub(in crate::interpreter) const fn core_function_proto_id(core_id: usize) -> usize {
    CORE_PROTO_TAG | core_id
}

#[inline]
pub(in crate::interpreter) const fn core_proto_id_of(proto_id: usize) -> Option<usize> {
    if proto_id & CORE_PROTO_TAG != 0 {
        Some(proto_id & !CORE_PROTO_TAG)
    } else {
        None
    }
}

/// Exact core counterpart of legacy `unset_reg_error`: local slots report the
/// uninitialized-local diagnostic; temporaries report the internal register
/// invariant error.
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
    pub(in crate::interpreter) fn core_reg_ref_line0(
        &self,
        fi: usize,
        reg: u32,
    ) -> IResult<&Value> {
        self.vm_frames[fi]
            .registers
            .get(reg as usize)
            .and_then(|v| v.as_ref())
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

    #[inline]
    pub(in crate::interpreter) fn core_reg_ref_named<'a>(
        &'a self,
        fi: usize,
        proto: &CoreProto,
        reg: u32,
        line: usize,
    ) -> IResult<&'a Value> {
        self.vm_frames[fi]
            .registers
            .get(reg as usize)
            .and_then(|v| v.as_ref())
            .ok_or_else(|| core_unset_reg_error(proto, reg, line))
    }

    /// Validate that a descriptor value source currently resolves without
    /// cloning or consuming it. Preserves first-source error order.
    pub(in crate::interpreter) fn core_check_value(
        &self,
        fi: usize,
        proto: &CoreProto,
        value: &CoreValue,
        line: usize,
    ) -> IResult<()> {
        match value {
            CoreValue::Register(reg) => {
                if self.vm_frames[fi]
                    .registers
                    .get(*reg as usize)
                    .and_then(|v| v.as_ref())
                    .is_some()
                {
                    Ok(())
                } else {
                    Err(core_unset_reg_error(proto, *reg as u32, line))
                }
            }
            CoreValue::Const(idx) => {
                if (proto.constants.get(*idx as usize)).is_some() {
                    Ok(())
                } else {
                    Err(err_kind(line, "value", "internal error: missing constant"))
                }
            }
        }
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
    /// local/parameter slot or constant is cloned, matching the legacy
    /// fallback-temp discipline.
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
                        .and_then(|v| v.take())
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

    /// Consume a register operand that is always a temp in lowering; lexical
    /// slots still clone.
    pub(in crate::interpreter) fn core_reg_take_or_clone(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        reg: u16,
        line: usize,
    ) -> IResult<Value> {
        if (reg as usize) >= proto.local_count as usize {
            self.vm_frames[fi]
                .registers
                .get_mut(reg as usize)
                .and_then(|v| v.take())
                .ok_or_else(|| core_unset_reg_error(proto, reg as u32, line))
        } else {
            self.core_reg_get_named(fi, proto, reg as u32, line)
        }
    }

    #[inline]
    pub(in crate::interpreter) fn core_is_async_function(&self, f: &Rc<VmFunctionVal>) -> bool {
        if let Some(core_id) = core_proto_id_of(f.proto_id) {
            self.vm_core_protos.get(core_id).map(|p| p.is_async).unwrap_or(false)
        } else {
            self.vm_protos.get(f.proto_id).map(|p| p.is_async).unwrap_or(false)
        }
    }

    /// Core counterpart of `vm_flow_error`: non-local flow escaping a frame
    /// pops/recycles the frame and reports the same diagnostics/line policy.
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
