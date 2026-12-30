//! Core VM dispatch loop, execution entry points, and error unwinding.

use super::*;
use super::core_runtime::{try_core_fast_step, CoreDispatch};
use crate::interpreter::vm::bytecode::core::{word_a, word_b, word_c, word_opcode, WIDE_OPCODE};
use crate::interpreter::vm::bytecode::core_isa::CoreOp;

fn proto_word_at(proto: &crate::interpreter::vm::bytecode::core::CoreProto, ip: usize) -> Option<u32> {
    proto.code.get(ip).copied()
}

pub(in crate::interpreter) enum Step {
    Continue,
    Finished(Value),
    /// The running task suspended at `await`; its frame segment stays
    /// on the VM stack for the scheduler slice to save into the task.
    Suspended,
}

/// Terminal outcome of one [`Interpreter::vm_dispatch_loop`] run: the single
/// tight dispatch loop shared by the synchronous runner and the task-slice
/// runner, which only map this outcome onto their own return types.
pub(in crate::interpreter) enum DispatchEnd {
    Finished(Value),
    Suspended,
    Failed(RuntimeError),
}

pub(in crate::interpreter) enum VmFlow {
    Break,
    Continue,
    Return,
}

impl Interpreter {
    /// Resolve top-level imports for a script/REPL batch into loaded modules
    /// and module-init steps. A dependency shared by two imports is planned
    /// once, at its first step position.
    pub(in crate::interpreter) fn prepare_repl_entry(&mut self, stmts: &[Stmt]) -> IResult<(Vec<crate::interpreter::LoadedModule>, Vec<InitStep>)> {
        let decls = crate::interpreter::extract_import_decls(stmts);
        let mut loaded: Vec<crate::interpreter::LoadedModule> = Vec::new();
        let mut steps: Vec<InitStep> = Vec::new();
        if !decls.is_empty() {
            let (prepared_loaded, resolved) = self.prepare_repl_imports(stmts, &decls)?;
            loaded = prepared_loaded;
            let mut planned: HashSet<usize> = HashSet::new();
            let by_id = crate::interpreter::loaded_module_index(&loaded);
            for decl in resolved {
                let dep_id = decl.dep_id.expect("resolved import");
                self.expand_module_init_steps(&mut loaded, &by_id, dep_id, &mut steps, &mut planned);
                steps.push(InitStep::Bind { importer: 0, decl });
            }
        }
        Ok((loaded, steps))
    }

    pub(in crate::interpreter) fn vm_run_repl(&mut self, stmts: &[Stmt]) -> IResult<Option<Value>> {
        self.vm_run_core_inner(stmts, true, false)
    }

    pub(in crate::interpreter) fn vm_run_stmts(&mut self, stmts: &[Stmt]) -> IResult<()> {
        self.vm_run_core_inner(stmts, false, true).map(|_| ())
    }

    /// The single tight core dispatch loop: one envelope serving both the
    /// synchronous runner and the task-slice runner. The active frame's proto
    /// is cached across straight-line execution; frame ip/last_ip are
    /// synchronized on suspension and error so handler lookup and task
    /// resumption observe identical state.
    pub(in crate::interpreter) fn vm_dispatch_loop(&mut self, base_depth: usize) -> DispatchEnd {
        let mut core_dispatch = CoreDispatch::new(self);
        loop {
            let Some(d) = core_dispatch.as_mut() else {
                return DispatchEnd::Failed(err_kind(
                    0,
                    "value",
                    "internal error: empty VM stack",
                ));
            };
            let cd_depth = d.depth;
            let mut start_ip = d.ip;
            let fi = cd_depth.saturating_sub(1);
            if cd_depth > 0 && self.vm_frames.len() == cd_depth {
                let safepoint_inactive = !self.safepoint_checks_active;
                let sweep_armed = self.collector.scoped_sweep_armed();
                let module_id = self.vm_frames[fi].module_id;
                let proto = &d.proto;
                let mut ip = d.ip;
                let frame = &mut self.vm_frames[fi];
                let mut empty_slots: [Option<Value>; 0] = [];
                let global_slots: &mut [Option<Value>] =
                    match self.loader.modules.get_mut(module_id) {
                        Some(env) => &mut env.global_slots,
                        None => &mut empty_slots,
                    };
                loop {
                    let Some(&word) = proto.code.get(ip) else {
                        break;
                    };
                    if (word & 0xFF) as u8 == WIDE_OPCODE {
                        break;
                    }
                    let step_ip = ip;
                    if !try_core_fast_step(
                        proto,
                        word,
                        &mut frame.registers,
                        &mut frame.loop_states,
                        &frame.captures,
                        &frame.bound_params,
                        global_slots,
                        safepoint_inactive,
                        sweep_armed,
                        &mut ip,
                    ) {
                        break;
                    }
                    let consume = proto.consume_mask_at(step_ip);
                    if consume != 0 {
                        let is_jump_if_false =
                            word_opcode(word) == CoreOp::JumpIfFalse.opcode();
                        if consume & 1 != 0 {
                            let operand = if is_jump_if_false {
                                word_a(word)
                            } else {
                                word_b(word)
                            };
                            if is_jump_if_false || operand & 0x80 == 0 {
                                let reg = operand as usize;
                                if reg < frame.registers.len() {
                                    frame.registers[reg] = Some(Value::None);
                                }
                            }
                        }
                        if consume & 2 != 0 && !is_jump_if_false {
                            let c = word_c(word);
                            if c & 0x80 == 0 {
                                let reg = c as usize;
                                if reg < frame.registers.len() {
                                    frame.registers[reg] = Some(Value::None);
                                }
                            }
                        }
                    }
                    #[cfg(feature = "vm-counters")]
                    self.exec_counters
                        .record_step(CoreOp::from_opcode((word & 0xFF) as u8).unwrap().opcode());
                }
                d.ip = ip;
                start_ip = ip;
            }
            // Bypass the generic decoder for the two hot frame-transition
            // instructions (CALL and RETURN) when encoded compactly.
            let result = {
                let ip = d.ip;
                let special = proto_word_at(&d.proto, ip);
                match special {
                    Some(word) if word_opcode(word) == CoreOp::Call.opcode() => {
                        let a = word_a(word);
                        let b = word_b(word);
                        match d.proto.calls.get(b as usize) {
                            Some(desc) => {
                                let line = d.proto.line_for(ip) as usize;
                                d.ip = ip + 1;
                                self.vm_core_call(fi, &d.proto, desc, a, line, ip, ip + 1)
                                    .map(|_| Step::Continue)
                            }
                            None => self.vm_core_step(&d.proto, &mut d.ip),
                        }
                    }
                    Some(word)
                        if word_opcode(word) == CoreOp::Return.opcode()
                            && d.proto.is_function =>
                    {
                        let a = word_a(word) as usize;
                        match self.vm_frames[fi]
                            .registers
                            .get_mut(a)
                            .and_then(|slot| slot.take())
                        {
                            Some(value) => {
                                d.ip = ip + 1;
                                self.vm_return_frame(value)
                            }
                            None => self.vm_core_step(&d.proto, &mut d.ip),
                        }
                    }
                    Some(word) if word_opcode(word) == CoreOp::ReturnNone.opcode() => {
                        d.ip = ip + 1;
                        self.vm_return_frame(Value::None)
                    }
                    _ => self.vm_core_step(&d.proto, &mut d.ip),
                }
            };
            match result {
                Ok(Step::Continue) => {
                    if self.vm_frames.len() != cd_depth {
                        d.refresh(self);
                    }
                }
                Ok(Step::Finished(value)) => return DispatchEnd::Finished(value),
                Ok(Step::Suspended) => {
                    if self.vm_frames.len() == cd_depth {
                        if let Some(frame) = self.vm_frames.last_mut() {
                            frame.last_ip = start_ip;
                            frame.ip = d.ip;
                        }
                    }
                    return DispatchEnd::Suspended;
                }
                Err(err) => {
                    if self.vm_frames.len() == cd_depth {
                        if let Some(frame) = self.vm_frames.last_mut() {
                            frame.last_ip = start_ip;
                            frame.ip = d.ip;
                        }
                    }
                    if self.vm_frames.len() <= base_depth {
                        return DispatchEnd::Failed(err);
                    }
                    match self.vm_handle_error(err, base_depth) {
                        Ok(()) => d.refresh(self),
                        Err(err) => return DispatchEnd::Failed(err),
                    }
                }
            }
        }
    }

    pub(in crate::interpreter) fn vm_run_until(&mut self, base_depth: usize) -> IResult<Value> {
        match self.vm_dispatch_loop(base_depth) {
            DispatchEnd::Finished(value) => Ok(value),
            DispatchEnd::Suspended => {
                Err(err_kind(0, "task", "internal error: await suspended outside a task slice"))
            }
            DispatchEnd::Failed(err) => Err(err),
        }
    }

    /// Propagate an error through core exception tables, recycling frames
    /// until a handler is found or the base depth is reached.
    pub(in crate::interpreter) fn vm_handle_error(&mut self, mut err: RuntimeError, base_depth: usize) -> IResult<()> {
        loop {
            if self.vm_frames.len() <= base_depth {
                return Err(err);
            }
            let fi = self.vm_frames.len() - 1;
            match self.vm_core_try_handle_error(fi, err) {
                Ok(()) => return Ok(()),
                Err(returned) => {
                    let frame = self.vm_frames.pop().expect("active frame");
                    self.vm_recycle_frame(frame);
                    err = returned;
                }
            }
        }
    }
}
