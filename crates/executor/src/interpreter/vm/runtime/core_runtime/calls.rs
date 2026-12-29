//! Core CALL / METHOD_CALL execution (descriptor-driven calls and methods).

use super::*;
use crate::interpreter::vm::bytecode::core::{CoreCallDesc, CoreMethodDesc, CoreMethodReceiver, CoreValue};
use levitas_core::ops::{arity, MethodFlags};

/// Evaluated core call arguments stored on the stack for the common 0..=8
/// positional / keyword-free case, spilling to a Vec only beyond that.
pub(in crate::interpreter) struct CoreCallArgs {
    inline: [Value; 8],
    inline_len: usize,
    heap: Option<Vec<Value>>,
    keywords: Vec<(String, Value)>,
}

impl CoreCallArgs {
    #[inline]
    pub(in crate::interpreter) fn positional(&self) -> &[Value] {
        match &self.heap {
            Some(values) => values.as_slice(),
            None => &self.inline[..self.inline_len],
        }
    }

    #[inline]
    pub(in crate::interpreter) fn keywords(&self) -> &[(String, Value)] {
        &self.keywords
    }

    fn into_evaluated(self) -> EvaluatedArgs {
        let CoreCallArgs {
            inline,
            inline_len,
            heap,
            keywords,
        } = self;
        let positional = match heap {
            Some(values) => values,
            None => inline[..inline_len].to_vec(),
        };
        EvaluatedArgs {
            positional,
            keywords,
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
        let mut inline: [Value; 8] = [const { Value::None }; 8];
        let mut inline_len = 0usize;
        let mut heap = None;
        if args.len() <= 8 {
            for (i, arg) in args.iter().enumerate() {
                inline[i] = self.core_value_take_operand(fi, proto, arg, line)?;
                inline_len = i + 1;
            }
        } else {
            let mut positional = Vec::with_capacity(args.len());
            for arg in args {
                positional.push(self.core_value_take_operand(fi, proto, arg, line)?);
            }
            heap = Some(positional);
        }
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
            inline,
            inline_len,
            heap,
            keywords,
        })
    }

    /// Fast synchronous callee frame build for the dominant case: no
    /// keywords, no defaults, and all arguments supplied positionally. Values
    /// are moved out of the stack-resident argument array instead of cloned.
    fn try_build_fast_sync_frame(
        &mut self,
        f: &Rc<VmFunctionVal>,
        proto: &CoreProto,
        args: &mut CoreCallArgs,
        line: usize,
        return_reg: Option<u16>,
    ) -> IResult<Option<Frame>> {
        if !args.keywords.is_empty() || args.heap.is_some() {
            return Ok(None);
        }
        let params = &proto.params;
        if args.inline_len != params.len() || params.iter().any(|p| p.has_default) {
            return Ok(None);
        }
        let reg_size = proto.max_registers.max(proto.local_count).max(1) as usize;
        let try_count = if proto.try_states.is_empty() {
            0
        } else {
            proto
                .try_states
                .iter()
                .map(|s| s.id as usize + 1)
                .max()
                .unwrap_or(proto.try_states.len())
                .max(proto.try_states.len())
        };
        let mut frame = self.vm_alloc_frame(
            f.proto_id,
            f.module_id,
            reg_size,
            0,
            try_count,
            f.captures.clone(),
            return_reg,
            line,
            false,
        );
        if let Some(slot) = proto.self_slot {
            let slot = slot as usize;
            if slot < frame.registers.len() {
                frame.registers[slot] = Some(Value::VmFunction(f.clone()));
            }
        }
        for (i, param) in params.iter().enumerate() {
            let slot = param.slot as usize;
            if slot >= frame.registers.len() {
                frame.registers.resize(slot + 1, None);
            }
            let value = std::mem::replace(&mut args.inline[i], Value::None);
            frame.registers[slot] = Some(value);
        }
        Ok(Some(frame))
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
        let mut args = self.core_collect_call_args(fi, proto, &desc.args, &desc.kwargs, line)?;
        match &callee {
            Value::VmFunction(f) => {
                let f = f.clone();
                let proto_rc = self.vm_core_protos.get(f.proto_id).cloned();
                let is_async = proto_rc.as_ref().is_some_and(|proto| proto.is_async);
                if !is_async && self.safepoint_checks_active {
                    self.vm_check_safepoint(line)?;
                }
                if f.interpreter_id != 0 && f.interpreter_id != self.id {
                    return Err(err_kind(
                        line,
                        "host",
                        "cannot call function from a different interpreter",
                    ));
                }
                if is_async {
                    let frame = self.vm_build_core_callee_frame(
                        &f,
                        args.positional(),
                        args.keywords(),
                        line,
                        None,
                        false,
                    )?;
                    let task = self.vm_make_task(TaskKind::VmFrame(frame), false);
                    self.reg_set(fi, dest, task);
                } else {
                    let fast_frame = match proto_rc.as_ref() {
                        Some(proto_ref) => self.try_build_fast_sync_frame(
                            &f,
                            proto_ref,
                            &mut args,
                            line,
                            Some(dest as u16),
                        )?,
                        None => None,
                    };
                    let frame = match fast_frame {
                        Some(frame) => frame,
                        None => self.vm_build_core_callee_frame(
                            &f,
                            args.positional(),
                            args.keywords(),
                            line,
                            Some(dest as u16),
                            false,
                        )?,
                    };
                    self.vm_frames[fi].last_ip = start_ip;
                    self.vm_frames[fi].ip = next_ip;
                    self.vm_frames.push(frame);
                }
            }
            Value::BuiltinRef(_) | Value::Builtin(_) if args.keywords().is_empty() => {
                let name: &str = match &callee {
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
                self.reg_set(fi, dest, result);
            }
            Value::NativeFunction(nf) if args.keywords().is_empty() => {
                let result = self.call_native_function_slice(nf, args.positional(), line)?;
                self.reg_set(fi, dest, result);
            }
            _ => {
                let result = self.call_value_with_args(&callee, args.into_evaluated(), line)?;
                self.reg_set(fi, dest, result);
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
                let info = self.core_root_info(fi, proto, &place.root);
                let root_name = info.name;
                let is_enum = matches!(
                    info.value,
                    Some(Value::EnumType(_)) | Some(Value::EnumValue(_))
                );
                let by_value = flags.contains(MethodFlags::COPY) || is_enum;
                let segments = self.core_place_seg_views(fi, proto, place, line)?;
                if by_value {
                    let mut owned = self.core_read_place(fi, proto, &info, &segments, line)?;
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
                let receiver_value = self.core_read_place(fi, proto, &info, &segments, line)?;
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
                let items = match &base {
                    Value::List(items) => (**items).clone(),
                    other => {
                        return Err(err_kind(
                            line,
                            "type",
                            format!("sort() must be called on a list, got {}", other.type_name()),
                        ))
                    }
                };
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
                drop(base);
                drop(info);
                let sorted = self.sorted_items(&items, args.positional(), line)?;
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
                let items = match &base {
                    Value::List(items) => (**items).clone(),
                    other => {
                        return Err(err_kind(
                            line,
                            "type",
                            format!("sort() must be called on a list, got {}", other.type_name()),
                        ))
                    }
                };
                let sorted = self.sorted_items(&items, args.positional(), line)?;
                drop(sorted);
                self.reg_set(fi, dest, Value::None);
                Ok(())
            }
        }
    }
}