//! Core bytecode dispatch: the 72 semantic operations and core error/inline
//! cleanup handling.

use super::*;
use crate::interpreter::vm::bytecode::core::{
    CoreConstructDesc, CoreForDesc, CoreHandlerAction,
};
use crate::interpreter::vm::bytecode::core_isa::CoreOp;
use levitas_core::ops::{apply_binary, apply_unary, index_slice, index_value, BinaryOp, UnaryOp};

/// Cached dispatch state for one core frame.
pub(in crate::interpreter) struct CoreDispatch {
    pub(in crate::interpreter) depth: usize,
    pub(in crate::interpreter) proto_id: usize,
    pub(in crate::interpreter) proto: Rc<CoreProto>,
    /// Previous frame transition's proto: call/return and recursive
    /// ping-pong revisit the last two protos, so swapping this cache back in
    /// avoids an `Rc<CoreProto>` clone and drop on every transition.
    pub(in crate::interpreter) prev_proto_id: usize,
    pub(in crate::interpreter) prev_proto: Option<Rc<CoreProto>>,
    pub(in crate::interpreter) ip: usize,
}

impl CoreDispatch {
    pub(in crate::interpreter) fn new(interp: &Interpreter) -> Option<Self> {
        let frame = interp.vm_frames.last()?;
        let proto = interp.vm_core_protos.get(frame.proto_id)?.clone();
        Some(Self {
            depth: interp.vm_frames.len(),
            proto_id: frame.proto_id,
            proto,
            prev_proto_id: usize::MAX,
            prev_proto: None,
            ip: frame.ip,
        })
    }

    /// Refresh after a frame push/pop/error-handler transition: the current
    /// frame's proto and saved ip become the dispatch state.
    pub(in crate::interpreter) fn refresh(&mut self, interp: &Interpreter) {
        let depth = interp.vm_frames.len();
        self.depth = depth;
        if depth == 0 {
            self.ip = 0;
            return;
        }
        let fi = depth - 1;
        let proto_id = interp.vm_frames[fi].proto_id;
        if proto_id != self.proto_id {
            if self.prev_proto_id == proto_id && self.prev_proto.is_some() {
                std::mem::swap(&mut self.proto, self.prev_proto.as_mut().expect("checked above"));
                std::mem::swap(&mut self.proto_id, &mut self.prev_proto_id);
            } else if let Some(proto) = interp.vm_core_protos.get(proto_id).cloned() {
                let old_proto = std::mem::replace(&mut self.proto, proto);
                self.prev_proto = Some(old_proto);
                self.prev_proto_id = self.proto_id;
                self.proto_id = proto_id;
            }
        }
        self.ip = interp.vm_frames[fi].ip;
    }
}

impl Interpreter {
    /// Clear inline cleanup ranges covering word `ip` on error propagation,
    /// innermost-first.
    pub(in crate::interpreter) fn vm_core_clear_active_inline_ranges(
        &mut self,
        fi: usize,
        proto: &CoreProto,
        ip: u32,
    ) {
        if proto.inline_ranges.is_empty() {
            return;
        }
        for range in proto.inline_ranges.iter().rev() {
            if ip >= range.start && ip < range.end {
                Self::vm_clear_temps_range_raw(
                    &mut self.vm_frames[fi].registers,
                    range.clear.base as usize,
                    range.clear.end as usize,
                );
                if let Some(res) = range.result_register {
                    let res = res as usize;
                    Self::vm_clear_temps_range_raw(
                        &mut self.vm_frames[fi].registers,
                        res,
                        res.saturating_add(1),
                    );
                }
            }
        }
    }

    /// Attempt to deliver `err` to a handler in core frame `fi`. Returns
    /// `Ok(())` when a handler was entered (err consumed) or `Err(err)`
    /// when this frame has no matching handler.
    pub(in crate::interpreter) fn vm_core_try_handle_error(
        &mut self,
        fi: usize,
        err: RuntimeError,
    ) -> Result<(), RuntimeError> {
        let proto_id = self.vm_frames[fi].proto_id;
        let Some(proto) = self.vm_core_protos.get(proto_id).cloned() else {
            return Err(err);
        };
        let ip = self.vm_frames[fi].last_ip as u32;
        self.vm_core_clear_active_inline_ranges(fi, &proto, ip);
        let mut found: Option<CoreExceptionHandler> = None;
        for h in &proto.exception_table {
            if ip >= h.start && ip < h.end {
                let replace = match &found {
                    None => true,
                    Some(prev) => {
                        h.start > prev.start || (h.start == prev.start && h.end < prev.end)
                    }
                };
                if replace {
                    found = Some(*h);
                }
            }
        }
        if let Some(h) = found {
            let waterline = h.waterline as usize;
            if waterline < self.vm_frames[fi].registers.len() {
                for slot in &mut self.vm_frames[fi].registers[waterline..] {
                    *slot = None;
                }
            }
            match h.action {
                CoreHandlerAction::Catch => {
                    self.vm_frames[fi].caught_error = Some(err.to_value());
                    self.vm_frames[fi].ip = h.target as usize;
                }
                CoreHandlerAction::Finally => {
                    let line = err.line();
                    if let Some(state) = self.vm_frames[fi].try_states.get_mut(h.try_id as usize) {
                        state.completion = Completion::Error;
                        state.value = None;
                        state.line = line;
                        state.error = Some(err);
                        state.from_finally = false;
                    } else {
                        return Err(err_kind(line, "value", "internal error: missing try state"));
                    }
                    self.vm_frames[fi].ip = h.target as usize;
                }
            }
            return Ok(());
        }
        Err(err)
    }

    pub(in crate::interpreter) fn vm_core_step(
        &mut self,
        proto: &CoreProto,
        ip: &mut usize,
    ) -> IResult<Step> {
        let depth = self.vm_frames.len();
        if depth == 0 {
            return Err(err_kind(0, "value", "internal error: empty VM stack"));
        }
        let fi = depth - 1;
        let start_ip = *ip;
        let line = proto.line_for(start_ip) as usize;
        let inst = decode_core_instruction(&proto.code, start_ip, line)?;
        *ip = inst.next_ip;
        #[cfg(feature = "vm-counters")]
        self.exec_counters.record_step(inst.op.opcode());
        let CoreInst {
            op,
            a,
            b,
            c,
            jump_target,
            ..
        } = inst;
        match op {
            CoreOp::Wide => Err(err_kind(line, "value", "internal error: WIDE opcode")),
            CoreOp::LoadConst => {
                let value = core_const(proto, b, line)?.clone();
                self.reg_set(fi, a, value);
                Ok(Step::Continue)
            }
            CoreOp::LoadNone => {
                self.reg_set(fi, a, Value::None);
                Ok(Step::Continue)
            }
            CoreOp::LoadTrue => {
                self.reg_set(fi, a, Value::Bool(true));
                Ok(Step::Continue)
            }
            CoreOp::LoadFalse => {
                self.reg_set(fi, a, Value::Bool(false));
                Ok(Step::Continue)
            }
            CoreOp::LoadLocal => {
                let slot = b as usize;
                let value = self.vm_frames[fi]
                    .registers
                    .get(slot)
                    .and_then(|v| v.clone())
                    .ok_or_else(|| {
                        uninitialized_error(
                            line,
                            proto
                                .local_names
                                .get(slot)
                                .map(|s| s.as_str())
                                .unwrap_or("<local>"),
                        )
                    })?;
                self.reg_set(fi, a, value);
                Ok(Step::Continue)
            }
            CoreOp::StoreLocal => {
                let value = self.vm_frames[fi]
                    .registers
                    .get(b as usize)
                    .cloned()
                    .flatten();
                let dest = a as usize;
                if dest >= self.vm_frames[fi].registers.len() {
                    self.vm_frames[fi].registers.resize(dest + 1, None);
                }
                self.vm_frames[fi].registers[dest] = value;
                Ok(Step::Continue)
            }
            CoreOp::LoadCapture => {
                let idx = b as usize;
                let value = self.vm_frames[fi]
                    .captures
                    .get(idx)
                    .and_then(|v| v.clone())
                    .ok_or_else(|| {
                        uninitialized_error(
                            line,
                            proto
                                .capture_names
                                .get(idx)
                                .map(|s| s.as_str())
                                .unwrap_or("<capture>"),
                        )
                    })?;
                self.reg_set(fi, a, value);
                Ok(Step::Continue)
            }
            CoreOp::LoadGlobal => {
                let slot = b as usize;
                let module_id = self.vm_frames[fi].module_id;
                let value = self.loader.modules[module_id]
                    .global_slots
                    .get(slot)
                    .and_then(|v| v.clone());
                let Some(value) = value else {
                    let name = self.loader.modules[module_id]
                        .global_names
                        .get(slot)
                        .cloned()
                        .unwrap_or_else(|| "<global>".to_string());
                    return Err(err_kind(
                        line,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    ));
                };
                self.reg_set(fi, a, value);
                Ok(Step::Continue)
            }
            CoreOp::StoreGlobal => {
                let value = self.vm_frames[fi]
                    .registers
                    .get_mut(b as usize)
                    .and_then(core_take_temp_slot);
                let module_id = self.vm_frames[fi].module_id;
                let slot = a as usize;
                if slot >= self.loader.modules[module_id].global_slots.len() {
                    return Err(err_kind(
                        line,
                        "value",
                        "internal error: global slot out of range",
                    ));
                }
                self.loader.modules[module_id].global_slots[slot] = value;
                Ok(Step::Continue)
            }
            CoreOp::LoadImport => {
                let name = proto
                    .names
                    .get(c as usize)
                    .map(String::as_str)
                    .unwrap_or("<import>");
                let module_id = self.vm_frames[fi].module_id;
                let slot = if b == IMPORT_SLOT_NONE as u32 {
                    None
                } else {
                    Some(b as u16)
                };
                let value = self.vm_import_value(module_id, slot, name, line)?;
                self.reg_set(fi, a, value);
                Ok(Step::Continue)
            }
            CoreOp::LoadName => {
                let name = proto
                    .names
                    .get(b as usize)
                    .map(String::as_str)
                    .unwrap_or("<name>");
                let module_id = self.vm_frames[fi].module_id;
                let value = {
                    let env = &self.loader.modules[module_id];
                    if let Some(v) = env.global_get(name) {
                        Some(v.clone())
                    } else if let Some(v) = env.import_get(name) {
                        Some(v.clone())
                    } else if let Some((_, s)) = builtin_static(name) {
                        Some(Value::BuiltinRef(s))
                    } else {
                        None
                    }
                };
                match value {
                    Some(v) => {
                        self.reg_set(fi, a, v);
                        Ok(Step::Continue)
                    }
                    None => Err(err_kind(
                        line,
                        "undefined",
                        format!("undefined variable '{}'", name),
                    )),
                }
            }
            CoreOp::LoadUndefined => {
                let name = proto
                    .names
                    .get(a as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("<name>");
                Err(err_kind(
                    line,
                    "undefined",
                    format!("undefined variable '{}'", name),
                ))
            }
            CoreOp::ClearTemps => {
                self.vm_clear_temps_range(fi, a as usize, b as usize);
                Ok(Step::Continue)
            }
            CoreOp::MoveReg => {
                let value = self.vm_frames[fi]
                    .registers
                    .get_mut(b as usize)
                    .and_then(core_take_temp_slot);
                let dest = a as usize;
                if dest >= self.vm_frames[fi].registers.len() {
                    self.vm_frames[fi].registers.resize(dest + 1, None);
                }
                self.vm_frames[fi].registers[dest] = value;
                Ok(Step::Continue)
            }
            CoreOp::UnaryNeg | CoreOp::UnaryNot | CoreOp::UnaryBitNot => {
                let uop = match op {
                    CoreOp::UnaryNeg => UnaryOp::Neg,
                    CoreOp::UnaryNot => UnaryOp::Not,
                    _ => UnaryOp::BitNot,
                };
                let value = self.core_reg_get_named(fi, proto, b, line)?;
                let out = apply_unary(uop, &value, line)?;
                self.reg_set(fi, a, out);
                if proto.consume_mask_at(start_ip) & 1 != 0
                    && !operand_is_const(b)
                    && (b as usize) >= proto.local_count as usize
                {
                    self.reg_set(fi, b, Value::None);
                }
                Ok(Step::Continue)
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
            | CoreOp::GtEq
            | CoreOp::In => {
                let bop = match op {
                    CoreOp::Add => BinaryOp::Add,
                    CoreOp::Sub => BinaryOp::Sub,
                    CoreOp::Mul => BinaryOp::Mul,
                    CoreOp::Div => BinaryOp::Div,
                    CoreOp::Rem => BinaryOp::Rem,
                    CoreOp::Pow => BinaryOp::Pow,
                    CoreOp::BitAnd => BinaryOp::BitAnd,
                    CoreOp::BitOr => BinaryOp::BitOr,
                    CoreOp::BitXor => BinaryOp::BitXor,
                    CoreOp::Shl => BinaryOp::Shl,
                    CoreOp::Shr => BinaryOp::Shr,
                    CoreOp::Eq => BinaryOp::Eq,
                    CoreOp::NotEq => BinaryOp::NotEq,
                    CoreOp::Lt => BinaryOp::Lt,
                    CoreOp::LtEq => BinaryOp::LtEq,
                    CoreOp::Gt => BinaryOp::Gt,
                    CoreOp::GtEq => BinaryOp::GtEq,
                    _ => BinaryOp::In,
                };
                let out = {
                    let regs = &self.vm_frames[fi].registers;
                    let lhs = core_operand_ref(regs, proto, b, line)?;
                    let rhs = core_operand_ref(regs, proto, c, line)?;
                    apply_binary(bop, lhs, rhs, line)?
                };
                self.reg_set(fi, a, out);
                let consume = proto.consume_mask_at(start_ip);
                if consume & 1 != 0
                    && !operand_is_const(b)
                    && (b as usize) >= proto.local_count as usize
                {
                    self.reg_set(fi, b, Value::None);
                }
                if consume & 2 != 0
                    && !operand_is_const(c)
                    && (c as usize) >= proto.local_count as usize
                {
                    self.reg_set(fi, c, Value::None);
                }
                Ok(Step::Continue)
            }
            CoreOp::Truthy => {
                let truthy = {
                    let regs = &self.vm_frames[fi].registers;
                    let value = regs
                        .get(b as usize)
                        .and_then(|v| v.as_ref())
                        .ok_or_else(|| core_unset_reg_error(proto, b, line))?;
                    value.truthy()
                };
                self.reg_set(fi, a, Value::Bool(truthy));
                Ok(Step::Continue)
            }
            CoreOp::Jump => {
                *ip = jump_target.expect("jump decoded with target");
                Ok(Step::Continue)
            }
            CoreOp::JumpIfFalse => {
                let take_branch = {
                    let regs = &self.vm_frames[fi].registers;
                    let cond = regs
                        .get(a as usize)
                        .and_then(|v| v.as_ref())
                        .ok_or_else(|| core_unset_reg_error(proto, a, line))?;
                    !cond.truthy()
                };
                if proto.consume_mask_at(start_ip) & 1 != 0
                    && (a as usize) >= proto.local_count as usize
                {
                    self.reg_set(fi, a, Value::None);
                }
                if take_branch {
                    *ip = jump_target.expect("jump decoded with target");
                }
                Ok(Step::Continue)
            }
            CoreOp::JumpIfBound => {
                if self.vm_frames[fi]
                    .bound_params
                    .get(a as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    *ip = jump_target.expect("jump decoded with target");
                }
                Ok(Step::Continue)
            }
            CoreOp::LoopJump => {
                if self.safepoint_checks_active {
                    self.vm_check_safepoint(line)?;
                }
                if self.collector.scoped_sweep_armed() {
                    self.scoped_cycle_safepoint();
                }
                *ip = jump_target.expect("jump decoded with target");
                Ok(Step::Continue)
            }
            CoreOp::Call => {
                let desc = proto
                    .calls
                    .get(b as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing call descriptor"))?;
                self.vm_core_call(fi, proto, desc, a, line, start_ip, inst.next_ip)?;
                Ok(Step::Continue)
            }
            CoreOp::MethodCall => {
                let desc = proto
                    .methods
                    .get(b as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing method descriptor"))?;
                let discard = desc.discard;
                self.vm_core_method_call(fi, proto, desc, a, line)?;
                if discard {
                    self.reg_set(fi, a, Value::None);
                }
                Ok(Step::Continue)
            }
            CoreOp::MakeClosure => {
                let child_id = b as usize;
                let value = self.vm_make_core_closure(fi, child_id, line)?;
                self.reg_set(fi, a, value);
                Ok(Step::Continue)
            }
            CoreOp::Await => {
                #[cfg(feature = "vm-counters")]
                {
                    self.exec_counters.awaits += 1;
                }
                let target = self.core_reg_get_named(fi, proto, b, line)?;
                self.vm_op_await(fi, a as u16, &target, line)
            }
            CoreOp::Return => {
                let value = self.core_reg_get_named(fi, proto, a, line)?;
                if !proto.is_function {
                    if proto.repl_result {
                        return self.vm_return_frame(value);
                    }
                    let err = self.vm_core_flow_error(VmFlow::Return, line, proto);
                    return Err(err);
                }
                self.vm_return_frame(value)
            }
            CoreOp::ReturnNone => self.vm_return_frame(Value::None),
            CoreOp::MakeList => {
                let desc = proto
                    .list_descs
                    .get(b as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing list descriptor"))?;
                {
                    let regs = &self.vm_frames[fi].registers;
                    for item in &desc.items {
                        core_check_value_regs(proto, regs, *item, line)?;
                    }
                }
                let mut items = Vec::with_capacity(desc.items.len());
                {
                    let regs = &mut self.vm_frames[fi].registers;
                    for item in &desc.items {
                        items.push(core_take_value_operand_regs(proto, regs, *item, line)?);
                    }
                }
                self.reg_set(fi, a, Value::list(items));
                Ok(Step::Continue)
            }
            CoreOp::MakeMap => {
                let desc = proto
                    .map_descs
                    .get(b as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing map descriptor"))?;
                {
                    let regs = &self.vm_frames[fi].registers;
                    for (key, value) in &desc.entries {
                        core_check_value_regs(proto, regs, *key, line)?;
                        core_check_value_regs(proto, regs, *value, line)?;
                    }
                }
                let mut pairs = Vec::with_capacity(desc.entries.len());
                {
                    let regs = &mut self.vm_frames[fi].registers;
                    for (key, value) in &desc.entries {
                        let k = core_take_value_operand_regs(proto, regs, *key, line)?;
                        let v = core_take_value_operand_regs(proto, regs, *value, line)?;
                        pairs.push((k, v));
                    }
                }
                let map = Value::map(pairs).map_err(|e| host_err(line, &e))?;
                self.reg_set(fi, a, map);
                Ok(Step::Continue)
            }
            CoreOp::ValidateMapKey => {
                let regs = &self.vm_frames[fi].registers;
                let key = regs
                    .get(a as usize)
                    .and_then(|v| v.as_ref())
                    .ok_or_else(|| core_unset_reg_error(proto, a, line))?;
                validate_map_key(key, line)?;
                Ok(Step::Continue)
            }
            CoreOp::GetAttr => {
                let desc = proto
                    .attr_descs
                    .get(c as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing attr descriptor"))?;
                let name = proto
                    .names
                    .get(desc.name as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("<attr>");
                let value = {
                    let regs = &self.vm_frames[fi].registers;
                    let base = regs
                        .get(b as usize)
                        .and_then(|v| v.as_ref())
                        .ok_or_else(|| core_unset_reg_error(proto, b, line))?;
                    match base {
                        Value::Module(mv) => Some(if let Some(slot) = desc.export {
                            self.module_export_slot(mv, slot, name, line)?
                        } else {
                            self.module_export_value(mv, name, line)?
                        }),
                        Value::Host(_) => None,
                        _ => Some(get_attribute(base, name, line)?),
                    }
                };
                let value = match value {
                    Some(value) => value,
                    None => {
                        let base = self.core_reg_get_named(fi, proto, b, line)?;
                        self.host_property(&base, name, line)?
                    }
                };
                self.reg_set(fi, a, value);
                if desc.consume_base {
                    self.reg_set(fi, b, Value::None);
                }
                Ok(Step::Continue)
            }
            CoreOp::GetIndex => {
                let desc = proto
                    .index_descs
                    .get(c as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing index descriptor"))?;
                let value = {
                    let regs = &self.vm_frames[fi].registers;
                    let base = regs
                        .get(b as usize)
                        .and_then(|v| v.as_ref())
                        .ok_or_else(|| core_unset_reg_error(proto, b, line))?;
                    let key = core_value_ref(proto, regs, desc.key, line)?;
                    index_value(base, key, line)?
                };
                self.reg_set(fi, a, value);
                if desc.consume_base {
                    self.reg_set(fi, b, Value::None);
                }
                Ok(Step::Continue)
            }
            CoreOp::Slice => {
                let desc = proto
                    .slice_descs
                    .get(c as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing slice descriptor"))?;
                let value = {
                    let regs = &self.vm_frames[fi].registers;
                    let base = regs
                        .get(b as usize)
                        .and_then(|v| v.as_ref())
                        .ok_or_else(|| core_unset_reg_error(proto, b, line))?;
                    let start = match desc.start {
                        Some(v) => Some(core_value_ref(proto, regs, v, line)?),
                        None => None,
                    };
                    let stop = match desc.stop {
                        Some(v) => Some(core_value_ref(proto, regs, v, line)?),
                        None => None,
                    };
                    let step = match desc.step {
                        Some(v) => Some(core_value_ref(proto, regs, v, line)?),
                        None => None,
                    };
                    index_slice(base, start, stop, step, line)?
                };
                self.reg_set(fi, a, value);
                Ok(Step::Continue)
            }
            CoreOp::Format => {
                let desc = proto
                    .format_descs
                    .get(b as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing format descriptor"))?;
                let mut capacity = 0usize;
                for part in &desc.parts {
                    match part {
                        CoreFormatPart::Text(t) => capacity += t.len(),
                        CoreFormatPart::Value(_) => capacity += 16,
                    }
                }
                let out = {
                    let regs = &self.vm_frames[fi].registers;
                    let mut out = String::with_capacity(capacity);
                    for part in &desc.parts {
                        match part {
                            CoreFormatPart::Text(text) => out.push_str(text),
                            CoreFormatPart::Value(value) => {
                                let v = core_value_ref(proto, regs, *value, line)?;
                                let _ = write!(&mut out, "{}", v);
                            }
                        }
                    }
                    out
                };
                self.reg_set(fi, a, Value::str_owned(out));
                for (index, part) in desc.parts.iter().enumerate() {
                    if desc.consume.get(index).copied().unwrap_or(false) {
                        if let CoreFormatPart::Value(CoreValue::Register(reg)) = part {
                            if (*reg as usize) >= proto.local_count as usize {
                                self.reg_set(fi, *reg as u32, Value::None);
                            }
                        }
                    }
                }
                Ok(Step::Continue)
            }
            CoreOp::Construct => {
                let desc = proto
                    .constructs
                    .get(b as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing construct descriptor"))?;
                match desc {
                    CoreConstructDesc::CheckHead { head } => {
                        self.vm_core_construct_check_head(fi, proto, head, line)?;
                    }
                    CoreConstructDesc::PrepareHead {
                        head,
                        name,
                        variant_selected,
                    } => {
                        self.vm_core_construct_prepare(
                            fi,
                            proto,
                            head,
                            *name,
                            *variant_selected,
                            a,
                            line,
                        )?;
                    }
                    _ => {
                        if let Some(value) = self.vm_core_construct(fi, proto, desc, line)? {
                            self.reg_set(fi, a, value);
                        }
                    }
                }
                Ok(Step::Continue)
            }
            CoreOp::AssignPlace => {
                let desc = proto
                    .assigns
                    .get(a as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing assign descriptor"))?;
                self.vm_core_assign_place(fi, proto, desc, line)?;
                Ok(Step::Continue)
            }
            CoreOp::BindPattern => {
                let desc = proto
                    .patterns
                    .get(a as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing pattern descriptor"))?;
                // BindPattern consumes its value operand in SSA; move a
                // temporary register value (lexical locals are copied).
                let value = if (b as usize) >= proto.local_count as usize {
                    self.vm_frames[fi]
                        .registers
                        .get_mut(b as usize)
                        .and_then(core_take_temp_slot)
                        .ok_or_else(|| {
                            err_kind(0, "value", "internal error: read of unset VM register")
                        })?
                } else {
                    self.core_reg_get_line0(fi, b)?
                };
                self.core_bind_pattern(fi, proto, desc, &value, line)?;
                Ok(Step::Continue)
            }
            CoreOp::TestPattern => {
                let desc = proto
                    .patterns
                    .get(a as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing pattern descriptor"))?;
                let matched = self.core_test_pattern_reg(fi, proto, desc, b, line)?;
                self.reg_set(fi, c, Value::Bool(matched));
                Ok(Step::Continue)
            }
            CoreOp::NoMatch => {
                let value = self.core_reg_get_line0(fi, a)?;
                Err(err_kind(
                    line,
                    "value",
                    format!("no match for value {}", value.repr()),
                ))
            }
            CoreOp::ResolveVariantHead => {
                let desc = proto
                    .variant_heads
                    .get(b as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing variant head descriptor"))?;
                let decl = {
                    let regs = &self.vm_frames[fi].registers;
                    let head = regs
                        .get(a as usize)
                        .and_then(|v| v.as_ref())
                        .ok_or_else(|| core_unset_reg_error(proto, a, line))?;
                    match head {
                        Value::EnumType(decl) => decl,
                        other => {
                            return Err(err_kind(
                                line,
                                "type",
                                format!(
                                    "variant pattern requires an enum type value, got {} (type {})",
                                    other.repr(),
                                    other.type_name()
                                ),
                            ));
                        }
                    }
                };
                let variant_name = proto
                    .names
                    .get(desc.variant as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("");
                let Some(variant_idx) = decl.variant_position(variant_name) else {
                    return Err(enum_has_no_variant(line, decl.name(), variant_name));
                };
                let Some(vdecl) = decl.variants().get(variant_idx) else {
                    return Err(enum_has_no_variant(line, decl.name(), variant_name));
                };
                for field_idx in &desc.fields {
                    let field_name = proto
                        .names
                        .get(*field_idx as usize)
                        .map(|s| s.as_str())
                        .unwrap_or("");
                    if vdecl.field_position(field_name).is_none() {
                        return Err(variant_has_no_field(
                            line,
                            decl.name(),
                            variant_name,
                            field_name,
                        ));
                    }
                }
                Ok(Step::Continue)
            }
            CoreOp::SetTryNormal => {
                let tid = a as usize;
                let Some(state) = self.vm_frames[fi].try_states.get_mut(tid) else {
                    return Err(err_kind(line, "value", "internal error: missing try state"));
                };
                state.completion = Completion::Normal;
                state.value = None;
                state.error = None;
                state.line = 0;
                state.from_finally = false;
                Ok(Step::Continue)
            }
            CoreOp::SetTryReturn => {
                let tid = a as usize;
                let value = self.core_reg_get_named(fi, proto, b, line)?;
                let Some(state) = self.vm_frames[fi].try_states.get_mut(tid) else {
                    return Err(err_kind(line, "value", "internal error: missing try state"));
                };
                state.completion = Completion::Return;
                state.value = Some(value);
                state.error = None;
                state.line = line;
                state.from_finally = false;
                Ok(Step::Continue)
            }
            CoreOp::SetTryJump => {
                let tid = a as usize;
                let Some(state) = self.vm_frames[fi].try_states.get_mut(tid) else {
                    return Err(err_kind(line, "value", "internal error: missing try state"));
                };
                state.completion = if b == 1 {
                    Completion::Break
                } else {
                    Completion::Continue
                };
                state.from_finally = b == 3;
                state.value = None;
                state.error = None;
                state.line = line;
                Ok(Step::Continue)
            }
            CoreOp::DispatchFinally => {
                let desc = proto
                    .finally_descs
                    .get(a as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing finally descriptor"))?;
                let tid = desc.try_id as usize;
                let (completion, value, err, state_line, from_finally) = {
                    let Some(state) = self.vm_frames[fi].try_states.get_mut(tid) else {
                        return Err(err_kind(line, "value", "internal error: missing try state"));
                    };
                    let from_finally = state.from_finally;
                    state.from_finally = false;
                    (
                        state.completion.clone(),
                        state.value.take(),
                        state.error.take(),
                        state.line,
                        from_finally,
                    )
                };
                match completion {
                    Completion::Normal => {
                        *ip = desc.after as usize;
                    }
                    Completion::Return => {
                        if let Some(outer) = &desc.outer {
                            let value = value.unwrap_or(Value::None);
                            let Some(state) =
                                self.vm_frames[fi].try_states.get_mut(outer.try_id as usize)
                            else {
                                return Err(err_kind(
                                    line,
                                    "value",
                                    "internal error: missing try state",
                                ));
                            };
                            state.completion = Completion::Return;
                            state.value = Some(value);
                            state.error = None;
                            state.line = state_line;
                            *ip = outer.finally as usize;
                        } else if proto.is_function {
                            return self.vm_return_frame(value.unwrap_or(Value::None));
                        } else {
                            let err = self.vm_core_flow_error(VmFlow::Return, state_line, proto);
                            return Err(err);
                        }
                    }
                    Completion::Break | Completion::Continue => {
                        let is_break = completion == Completion::Break;
                        let target = if is_break {
                            desc.break_target
                        } else {
                            desc.continue_target
                        };
                        if let Some(outer) = &desc.outer_jump {
                            let Some(state) =
                                self.vm_frames[fi].try_states.get_mut(outer.try_id as usize)
                            else {
                                return Err(err_kind(
                                    line,
                                    "value",
                                    "internal error: missing try state",
                                ));
                            };
                            state.completion = completion;
                            state.value = None;
                            state.error = None;
                            state.line = state_line;
                            state.from_finally = from_finally;
                            *ip = outer.finally as usize;
                        } else if let Some(t) = target {
                            if !is_break
                                && !from_finally
                                && self.safepoint_checks_active
                            {
                                self.vm_check_safepoint(state_line)?;
                            }
                            *ip = t as usize;
                        } else {
                            let flow = if is_break {
                                VmFlow::Break
                            } else {
                                VmFlow::Continue
                            };
                            let err = self.vm_core_flow_error(flow, state_line, proto);
                            return Err(err);
                        }
                    }
                    Completion::Error => {
                        if let Some(err) = err {
                            return Err(err);
                        }
                        return Err(err_kind(
                            state_line,
                            "value",
                            "internal error: missing pending error",
                        ));
                    }
                }
                Ok(Step::Continue)
            }
            CoreOp::ClearCaught => {
                self.vm_frames[fi].caught_error = None;
                Ok(Step::Continue)
            }
            CoreOp::BindCaught => {
                let target = proto
                    .binding_targets
                    .get(a as usize)
                    .copied()
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing binding target"))?;
                let value = self.vm_frames[fi]
                    .caught_error
                    .take()
                    .unwrap_or(Value::None);
                match target {
                    CoreBindingTarget::Register(slot) => {
                        let slot = slot as usize;
                        if slot >= self.vm_frames[fi].registers.len() {
                            self.vm_frames[fi].registers.resize(slot + 1, None);
                        }
                        self.vm_frames[fi].registers[slot] = Some(value);
                        Ok(Step::Continue)
                    }
                    CoreBindingTarget::Global(slot) => {
                        let module_id = self.vm_frames[fi].module_id;
                        let slot = slot as usize;
                        if slot >= self.loader.modules[module_id].global_slots.len() {
                            return Err(err_kind(
                                line,
                                "value",
                                "internal error: global slot out of range",
                            ));
                        }
                        self.loader.modules[module_id].global_slots[slot] = Some(value);
                        Ok(Step::Continue)
                    }
                    CoreBindingTarget::Import { name, .. } => {
                        let name = proto
                            .names
                            .get(name as usize)
                            .map(|s| s.as_str())
                            .unwrap_or("<import>");
                        Err(err_kind(
                            line,
                            "immutable",
                            format!("cannot assign to imported binding '{}'", name),
                        ))
                    }
                }
            }
            CoreOp::Throw => {
                let value = self.core_reg_get_named(fi, proto, a, line)?;
                Err(match &value {
                    Value::Error(_) => {
                        RuntimeError::from_value(&value, line).expect("error checked")
                    }
                    Value::Str(s) => RuntimeError::from_thrown_string(line, s),
                    _ => err_kind(line, "type", "can only throw an error or string"),
                })
            }
            CoreOp::Raise => {
                let desc = proto
                    .raises
                    .get(a as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing raise descriptor"))?;
                let kind = proto
                    .names
                    .get(desc.kind as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("value");
                let message = proto
                    .names
                    .get(desc.message as usize)
                    .map(|s| s.as_str())
                    .unwrap_or("");
                Err(err_kind(line, kind, message))
            }
            CoreOp::FlowBreak => {
                let err = self.vm_core_flow_error(VmFlow::Break, line, proto);
                Err(err)
            }
            CoreOp::FlowContinue => {
                let err = self.vm_core_flow_error(VmFlow::Continue, line, proto);
                Err(err)
            }
            CoreOp::FlowReturn => {
                let err = self.vm_core_flow_error(VmFlow::Return, line, proto);
                Err(err)
            }
            CoreOp::ForPrepare => {
                let base = a as usize;
                let desc = proto
                    .for_descs
                    .get(b as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing for descriptor"))?;
                match desc {
                    CoreForDesc::PrepareIter => {
                        let kind = {
                            let regs = &self.vm_frames[fi].registers;
                            let iter_val = regs
                                .get(base)
                                .and_then(|v| v.as_ref())
                                .ok_or_else(|| core_unset_reg_error(proto, base as u32, line))?;
                            match iter_val {
                                Value::Host(h) if h.descriptor().is_iterator() => LoopIterKind::Host,
                                Value::List(_) => LoopIterKind::List,
                                Value::Map(_) => LoopIterKind::Map,
                                Value::Bytes(_) => LoopIterKind::Bytes,
                                Value::Str(_) => LoopIterKind::Str,
                                other => {
                                    return Err(err_kind(
                                        line,
                                        "type",
                                        format!("cannot iterate over {}", other.type_name()),
                                    ))
                                }
                            }
                        };
                        let needed = base + 4;
                        if self.vm_frames[fi].registers.len() < needed {
                            self.vm_frames[fi].registers.resize(needed, None);
                        }
                        let frame = &mut self.vm_frames[fi];
                        if kind == LoopIterKind::Host {
                            frame.registers[base + 1] = Some(Value::None);
                            frame.registers[base + 2] = Some(Value::None);
                            frame.registers[base + 3] = Some(Value::None);
                        } else {
                            let iter_val = frame.registers[base].take();
                            frame.registers[base + 1] = iter_val;
                            frame.registers[base + 2] = Some(Value::None);
                            frame.registers[base + 3] = Some(Value::None);
                        }
                        if base >= frame.loop_states.len() {
                            frame.loop_states.resize(base + 1, None);
                        }
                        frame.loop_states[base] = Some(LoopState::Iter { kind, idx: 0 });
                    }
                    CoreForDesc::PrepareRange { start, stop, step } => {
                        let start_val = self.core_value_take_operand(fi, proto, start, line)?;
                        let stop_val = self.core_value_take_operand(fi, proto, stop, line)?;
                        let step_val = match step {
                            Some(v) => Some(self.core_value_take_operand(fi, proto, v, line)?),
                            None => None,
                        };
                        let spec = match step_val {
                            Some(s) => range_spec(&[start_val, stop_val, s], line)?,
                            None => range_spec(&[start_val, stop_val], line)?,
                        };
                        let needed = base + 4;
                        if self.vm_frames[fi].registers.len() < needed {
                            self.vm_frames[fi].registers.resize(needed, None);
                        }
                        let frame = &mut self.vm_frames[fi];
                        frame.registers[base] = Some(Value::None);
                        frame.registers[base + 1] = Some(Value::None);
                        frame.registers[base + 2] = Some(Value::None);
                        frame.registers[base + 3] = Some(Value::None);
                        if base >= frame.loop_states.len() {
                            frame.loop_states.resize(base + 1, None);
                        }
                        frame.loop_states[base] = Some(LoopState::Range {
                            cur: spec.start,
                            step: spec.step,
                            remaining: spec.count,
                        });
                    }
                    CoreForDesc::ValidateEnumerate { source } => {
                        let bad = {
                            let regs = &self.vm_frames[fi].registers;
                            let source_val = core_value_ref(proto, regs, *source, line)?;
                            match source_val {
                                Value::List(_)
                                | Value::Map(_)
                                | Value::Bytes(_)
                                | Value::Str(_) => None,
                                other => Some(other.type_name()),
                            }
                        };
                        if let Some(kind) = bad {
                            return Err(err_kind(
                                line,
                                "type",
                                format!(
                                    "enumerate() expects a list, string, map or bytes, got {}",
                                    kind
                                ),
                            ));
                        }
                    }
                    _ => {
                        return Err(err_kind(
                            line,
                            "value",
                            "internal error: FOR_PREPARE requires a prepare descriptor",
                        ))
                    }
                }
                Ok(Step::Continue)
            }
            CoreOp::ForNext => {
                let base = a as usize;
                let desc = proto
                    .for_descs
                    .get(b as usize)
                    .ok_or_else(|| err_kind(line, "value", "internal error: missing for descriptor"))?;
                match desc {
                    CoreForDesc::IterNext {
                        item,
                        done,
                        backedge_safepoint,
                        clear,
                    } => {
                        if let Some(watermark) = clear {
                            self.vm_clear_temps_range(
                                fi,
                                watermark.base as usize,
                                watermark.end as usize,
                            );
                        }
                        if *backedge_safepoint && self.safepoint_checks_active {
                            self.vm_check_safepoint(line)?;
                        }
                        let iter_state = match self.vm_frames[fi]
                            .loop_states
                            .get(base)
                            .copied()
                            .flatten()
                        {
                            Some(LoopState::Iter { kind, idx }) => Some((kind, idx)),
                            _ => None,
                        };
                        match iter_state {
                            Some((LoopIterKind::Host, _)) => {
                                let host_val = self.vm_frames[fi]
                                    .registers
                                    .get(base)
                                    .and_then(|v| v.clone());
                                match host_val {
                                    Some(iter_val @ Value::Host(_)) => {
                                        match self.host_iterator_step(&iter_val, line)? {
                                            Some(next_item) => {
                                                self.reg_set(fi, *item as u32, next_item);
                                            }
                                            None => {
                                                if (*item as usize) >= proto.local_count as usize {
                                    self.reg_set(fi, *item as u32, Value::None);
                                }
                                                *ip = *done as usize;
                                            }
                                        }
                                    }
                                    _ => {
                                        if (*item as usize) >= proto.local_count as usize {
                                    self.reg_set(fi, *item as u32, Value::None);
                                }
                                        *ip = *done as usize;
                                    }
                                }
                            }
                            Some((kind, idx)) => {
                                let snapshot = self.vm_frames[fi]
                                    .registers
                                    .get(base + 1)
                                    .and_then(|v| v.as_ref());
                                let next = loop_snapshot_next(snapshot, kind, idx);
                                if let Some((next_item, next_idx)) = next {
                                    self.reg_set(fi, *item as u32, next_item);
                                    let frame = &mut self.vm_frames[fi];
                                    if let Some(slot) = frame.loop_states.get_mut(base) {
                                        *slot = Some(LoopState::Iter {
                                            kind,
                                            idx: next_idx,
                                        });
                                    }
                                } else {
                                    if (*item as usize) >= proto.local_count as usize {
                                    self.reg_set(fi, *item as u32, Value::None);
                                }
                                    *ip = *done as usize;
                                }
                            }
                            None => {
                                if (*item as usize) >= proto.local_count as usize {
                                    self.reg_set(fi, *item as u32, Value::None);
                                }
                                *ip = *done as usize;
                            }
                        }
                    }
                    CoreForDesc::RangeNext {
                        item,
                        done,
                        backedge_safepoint,
                        clear,
                        ..
                    } => {
                        if let Some(watermark) = clear {
                            self.vm_clear_temps_range(
                                fi,
                                watermark.base as usize,
                                watermark.end as usize,
                            );
                        }
                        if *backedge_safepoint && self.safepoint_checks_active {
                            self.vm_check_safepoint(line)?;
                        }
                        let state = match self.vm_frames[fi]
                            .loop_states
                            .get(base)
                            .copied()
                            .flatten()
                        {
                            Some(LoopState::Range {
                                cur,
                                step,
                                remaining,
                            }) => Some((cur, step, remaining)),
                            _ => None,
                        };
                        match state {
                            Some((cur, step, remaining)) if remaining > 0 => {
                                self.reg_set(fi, *item as u32, Value::int(cur));
                                let next_remaining = remaining - 1;
                                let frame = &mut self.vm_frames[fi];
                                if let Some(slot) = frame.loop_states.get_mut(base) {
                                    *slot = Some(LoopState::Range {
                                        cur: if next_remaining > 0 {
                                            cur.wrapping_add(step)
                                        } else {
                                            cur
                                        },
                                        step,
                                        remaining: next_remaining,
                                    });
                                }
                            }
                            _ => {
                                if (*item as usize) >= proto.local_count as usize {
                                    self.reg_set(fi, *item as u32, Value::None);
                                }
                                *ip = *done as usize;
                            }
                        }
                    }
                    _ => {
                        return Err(err_kind(
                            line,
                            "value",
                            "internal error: FOR_NEXT requires a step descriptor",
                        ))
                    }
                }
                Ok(Step::Continue)
            }
        }
    }
}
