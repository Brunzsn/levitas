//! Core VM dispatch loop, execution entry points, and error unwinding.

use super::*;
use super::core_runtime::CoreDispatch;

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
            if !core_dispatch
                .as_ref()
                .map(|d| d.matches(self))
                .unwrap_or(false)
            {
                core_dispatch = CoreDispatch::new(self);
            }
            let (result, start_ip, next_ip, cd_depth) = {
                let Some(cd) = core_dispatch.as_mut() else {
                    return DispatchEnd::Failed(err_kind(
                        0,
                        "value",
                        "internal error: empty VM stack",
                    ));
                };
                let proto = cd.proto.clone();
                let start_ip = cd.ip;
                let result = self.vm_core_step(&proto, &mut cd.ip);
                (result, start_ip, cd.ip, cd.depth)
            };
            match result {
                Ok(Step::Continue) => {
                    if self.vm_frames.len() != cd_depth {
                        core_dispatch = None;
                    }
                }
                Ok(Step::Finished(value)) => return DispatchEnd::Finished(value),
                Ok(Step::Suspended) => {
                    if self.vm_frames.len() == cd_depth {
                        if let Some(frame) = self.vm_frames.last_mut() {
                            frame.last_ip = start_ip;
                            frame.ip = next_ip;
                        }
                    }
                    return DispatchEnd::Suspended;
                }
                Err(err) => {
                    if self.vm_frames.len() == cd_depth {
                        if let Some(frame) = self.vm_frames.last_mut() {
                            frame.last_ip = start_ip;
                            frame.ip = next_ip;
                        }
                    }
                    if self.vm_frames.len() <= base_depth {
                        return DispatchEnd::Failed(err);
                    }
                    match self.vm_handle_error(err, base_depth) {
                        Ok(()) => core_dispatch = None,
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
