//! Core CALL / METHOD_CALL execution (descriptor-driven calls and methods).

use super::*;
use crate::interpreter::vm::bytecode::core::{CoreCallDesc, CoreMethodDesc, CoreMethodReceiver, CoreSlotRef, CoreValue};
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

impl Interpreter {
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
                // Hot recursive-call path: no keywords, no defaults, all
                // parameters supplied positionally. Evaluate arguments
                // straight from caller operands into the callee frame,
                // skipping the intermediate CoreCallArgs buffer; the owned
                // callee value moves into the callee's self slot instead of
                // cloning an Rc handle.
                if !is_async {
                    if let Some(cp) = callee_proto {
                        if desc.kwargs.is_empty()
                            && desc.args.len() == cp.params.len()
                            && !cp.params.iter().any(|p| p.has_default)
                        {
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
                                0,
                                try_count,
                                Captures::Empty,
                                Some(dest as u16),
                                line,
                                false,
                            );
                            frame.discard_return = desc.discard;
                            let fill = {
                                let caller_regs = &mut self.vm_frames[fi].registers;
                                let mut fill_err: Option<RuntimeError> = None;
                                for (i, arg) in desc.args.iter().enumerate() {
                                    let Some(value) =
                                        fast_take_operand(proto, caller_regs, *arg)
                                    else {
                                        fill_err = Some(match arg {
                                            CoreValue::Register(reg) => {
                                                core_unset_reg_error(proto, *reg as u32, line)
                                            }
                                            CoreValue::Const(_) => err_kind(
                                                line,
                                                "value",
                                                "internal error: missing constant",
                                            ),
                                        });
                                        break;
                                    };
                                    let slot = cp.params[i].slot as usize;
                                    if slot >= frame.registers.len() {
                                        frame.registers.resize(slot + 1, None);
                                    }
                                    frame.registers[slot] = Some(value);
                                }
                                fill_err
                            };
                            if let Some(err) = fill {
                                self.vm_recycle_frame(frame);
                                return Err(err);
                            }
                            if self.safepoint_checks_active {
                                if let Err(err) = self.vm_check_safepoint(line) {
                                    self.vm_recycle_frame(frame);
                                    return Err(err);
                                }
                            }
                            if f_rc.interpreter_id != 0 && f_rc.interpreter_id != self.id {
                                self.vm_recycle_frame(frame);
                                return Err(err_kind(
                                    line,
                                    "host",
                                    "cannot call function from a different interpreter",
                                ));
                            }
                            frame.captures = f_rc.captures.clone();
                            if let Some(slot) = self_slot {
                                let slot = slot as usize;
                                if slot < frame.registers.len() {
                                    frame.registers[slot] = Some(Value::VmFunction(f_rc));
                                }
                            }
                            self.vm_frames[fi].last_ip = start_ip;
                            self.vm_frames[fi].ip = next_ip;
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
                if !args.keywords().is_empty() {
                    return Err(err_kind(line, "arity", "sort() does not accept keyword arguments"));
                }
                if matches!(base, Value::Module(_)) {
                    let out = self
                        .vm_call_module_export(&base, "sort", args.into_evaluated(), line)?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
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
                if !args.keywords().is_empty() {
                    return Err(err_kind(line, "arity", "sort() does not accept keyword arguments"));
                }
                if matches!(base, Value::Module(_)) {
                    let out = self
                        .vm_call_module_export(&base, "sort", args.into_evaluated(), line)?;
                    self.reg_set(fi, dest, out);
                    return Ok(());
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