//! Core-frame allocation, parameter binding, captures, and closure values.

use super::*;

/// Evaluate one core capture source against the defining frame, preserving
/// uninitialized-capture `None` markers exactly like legacy
/// `eval_capture_source`.
pub(in crate::interpreter) fn core_eval_capture_source(
    frame: &Frame,
    source: CoreCaptureSource,
) -> Option<Value> {
    match source {
        CoreCaptureSource::ParentLocal(slot) => {
            frame.registers.get(slot as usize).cloned().flatten()
        }
        CoreCaptureSource::ParentCapture(idx) => {
            frame.captures.get(idx as usize).cloned().flatten()
        }
    }
}

pub(in crate::interpreter) fn core_captures_from_sources(
    frame: &Frame,
    sources: &[CoreCaptureSource],
) -> Captures {
    match sources.len() {
        0 => Captures::Empty,
        1 => Captures::One(core_eval_capture_source(frame, sources[0])),
        2 => core_captures_small::<2>(frame, sources),
        3 => core_captures_small::<3>(frame, sources),
        4 => core_captures_small::<4>(frame, sources),
        5 => core_captures_small::<5>(frame, sources),
        6 => core_captures_small::<6>(frame, sources),
        7 => core_captures_small::<7>(frame, sources),
        8 => core_captures_small::<8>(frame, sources),
        _ => {
            let mut slots: Vec<Option<Value>> = Vec::with_capacity(sources.len().max(16));
            for &source in sources {
                slots.push(core_eval_capture_source(frame, source));
            }
            Captures::from(slots)
        }
    }
}

pub(in crate::interpreter) fn core_captures_small<const N: usize>(
    frame: &Frame,
    sources: &[CoreCaptureSource],
) -> Captures {
    debug_assert_eq!(sources.len(), N);
    let slots: [Option<Value>; N] =
        std::array::from_fn(|i| core_eval_capture_source(frame, sources[i]));
    Captures::Many(Rc::from(&slots[..]))
}

impl Interpreter {
    /// Build and fill a core callee frame from already-evaluated argument
    /// values. Arity/keyword/default diagnostics and check order mirror the
    /// legacy VM function call path exactly.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::interpreter) fn vm_build_core_callee_frame(
        &mut self,
        f: &Rc<VmFunctionVal>,
        positional: &[Value],
        keywords: &[(String, Value)],
        line: usize,
        return_reg: Option<u16>,
        external: bool,
    ) -> IResult<Frame> {
        let core_id = core_proto_id_of(f.proto_id)
            .ok_or_else(|| err_kind(line, "host", "function bytecode is no longer available"))?;
        let proto = self
            .vm_core_protos
            .get(core_id)
            .cloned()
            .ok_or_else(|| err_kind(line, "host", "function bytecode is no longer available"))?;
        let params = &proto.params;
        let display_name = || f.name.as_deref().unwrap_or("<function>");
        if positional.len() > params.len() {
            return Err(err_kind(
                line,
                "arity",
                format!(
                    "function '{}' expects at most {} argument(s), got {}",
                    display_name(),
                    params.len(),
                    positional.len()
                ),
            ));
        }
        let reg_size = proto.max_registers.max(proto.local_count).max(1) as usize;
        let self_slot = proto.self_slot;
        let try_count = proto
            .try_states
            .iter()
            .map(|s| s.id as usize + 1)
            .max()
            .unwrap_or(proto.try_states.len())
            .max(proto.try_states.len());
        let has_default = params.iter().any(|p| p.has_default);
        let required_until = params
            .iter()
            .rposition(|p| !p.has_default)
            .map(|i| i + 1)
            .unwrap_or(0);
        let bound_sized = has_default || !keywords.is_empty();
        let bound_len = if bound_sized { params.len() } else { 0 };
        let mut frame = self.vm_alloc_frame(
            core_id,
            f.module_id,
            reg_size,
            bound_len,
            try_count,
            f.captures.clone(),
            return_reg,
            line,
            external,
        );
        frame.is_core = true;
        let fill: IResult<()> = (|| {
            if let Some(slot) = self_slot {
                let slot = slot as usize;
                if slot < frame.registers.len() {
                    frame.registers[slot] = Some(Value::VmFunction(f.clone()));
                }
            }
            for (i, arg) in positional.iter().enumerate() {
                let slot = params[i].slot as usize;
                if slot >= frame.registers.len() {
                    frame.registers.resize(slot + 1, None);
                }
                frame.registers[slot] = Some(arg.clone());
                if bound_sized {
                    frame.bound_params[i] = true;
                }
            }
            for (keyword, value) in keywords {
                let Some(idx) = params.iter().position(|p| p.name == *keyword) else {
                    return Err(unexpected_keyword_error(line, display_name(), keyword));
                };
                if frame.bound_params.get(idx).copied().unwrap_or(false) {
                    return Err(multiple_values_error(line, display_name(), keyword));
                }
                let slot = params[idx].slot as usize;
                if slot >= frame.registers.len() {
                    frame.registers.resize(slot + 1, None);
                }
                frame.registers[slot] = Some(value.clone());
                if bound_sized {
                    frame.bound_params[idx] = true;
                }
            }
            let supplied = positional.len() + keywords.len();
            let covered = supplied == params.len()
                || (keywords.is_empty() && positional.len() >= required_until);
            if !covered {
                let mut missing: Vec<String> = Vec::new();
                for (i, p) in params.iter().enumerate() {
                    let bound = if bound_sized {
                        frame.bound_params.get(i).copied().unwrap_or(false)
                    } else {
                        i < positional.len()
                    };
                    if !p.has_default && !bound {
                        missing.push(format!("'{}'", p.name));
                    }
                }
                if !missing.is_empty() {
                    return Err(missing_required_error(line, display_name(), &missing));
                }
            }
            Ok(())
        })();
        match fill {
            Ok(()) => Ok(frame),
            Err(err) => {
                self.vm_recycle_frame(frame);
                Err(err)
            }
        }
    }

    pub(in crate::interpreter) fn vm_root_core_frame(
        &mut self,
        proto_id: usize,
        module_id: usize,
    ) -> IResult<Frame> {
        let proto = self
            .vm_core_protos
            .get(proto_id)
            .cloned()
            .ok_or_else(|| err_kind(0, "value", "internal error: missing core proto"))?;
        let reg_size = proto.max_registers.max(proto.local_count).max(1) as usize;
        let try_count = proto
            .try_states
            .iter()
            .map(|s| s.id as usize + 1)
            .max()
            .unwrap_or(proto.try_states.len())
            .max(proto.try_states.len());
        let mut frame = self.vm_alloc_frame(
            proto_id,
            module_id,
            reg_size,
            0,
            try_count,
            self.empty_captures.clone(),
            None,
            0,
            false,
        );
        frame.is_core = true;
        frame.ip = proto.entry as usize;
        Ok(frame)
    }

    /// Construct a core closure value for `child_id` capturing from the current
    /// frame. The function value stores a tagged proto id so all call paths
    /// route it to the core engine.
    pub(in crate::interpreter) fn vm_make_core_closure(
        &mut self,
        fi: usize,
        child_id: usize,
        line: usize,
    ) -> IResult<Value> {
        let child = self
            .vm_core_protos
            .get(child_id)
            .cloned()
            .ok_or_else(|| err_kind(line, "value", "internal error: missing child proto"))?;
        let module_id = self.vm_frames[fi].module_id;
        let captures = core_captures_from_sources(&self.vm_frames[fi], &child.capture_sources);
        let module_identity = self.loader.modules.get(module_id).map(|env| env.identity.clone());
        let name = if child.name.is_empty() || child.name == "<function>" {
            None
        } else {
            if self.core_closure_names.len() <= child_id {
                self.core_closure_names.resize(child_id + 1, None);
            }
            let entry = &mut self.core_closure_names[child_id];
            Some(
                entry
                    .get_or_insert_with(|| Rc::from(child.name.as_str()))
                    .clone(),
            )
        };
        let func = VmFunctionVal {
            name,
            proto_id: core_function_proto_id(child_id),
            captures,
            module_id,
            module_identity,
            interpreter_id: self.id,
        };
        Ok(Value::VmFunction(Rc::new(func)))
    }
}
