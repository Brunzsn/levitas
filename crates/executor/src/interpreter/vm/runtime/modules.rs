//! Resumable module-initialization steps and driving.

use super::*;

/// One step of resumable module initialization in the root task
/// (SPEC 6.7/9.5): dependencies initialize and bind before the importer
/// body, dependency-first and sequentially.
#[derive(Clone)]
pub(in crate::interpreter) enum InitStep {
    Bind { importer: usize, decl: crate::interpreter::ImportDeclInfo },
    /// Module/unit run step: compiles through HIR -> SSA -> LIR ->
    /// CoreProto and executes on the 73-op core runtime.
    Run { module_id: usize, dynamic: bool, flow_line_zero: bool, repl_result: bool },
    Freeze { module_id: usize },
}

/// Resumable module-initialization state, taken out of the root task
/// runtime for the duration of each scheduler slice.
pub(in crate::interpreter) struct ModuleInitProgress {
    pub loaded: Vec<crate::interpreter::LoadedModule>,
    /// `id -> position in loaded`, built once when the drive starts so
    /// each Run step resolves its module in O(1) (first entry wins, as
    /// first-match linear semantics); `loaded` keeps load order.
    pub loaded_by_id: HashMap<usize, usize>,
    pub steps: Vec<InitStep>,
    pub pos: usize,
    pub frame_started: bool,
    /// Value of the most recently finished Run step (the REPL result).
    pub result: Value,
}

impl Interpreter {
    /// Drive resumable module initialization for the root task: bind,
    /// run (suspending at top-level awaits), and freeze steps in order.
    pub(in crate::interpreter) fn vm_run_init_progress(&mut self, progress: &mut ModuleInitProgress, base: usize) -> SliceResult {
        loop {
            let step = match progress.steps.get(progress.pos) {
                None => return SliceResult::Finished(progress.result.clone()),
                Some(step) => step.clone(),
            };
            match step {
                InitStep::Bind { importer, decl } => match self.bind_import_decl(importer, &decl) {
                    Ok(()) => progress.pos += 1,
                    Err(err) => return SliceResult::Failed(err),
                },
                InitStep::Run { module_id, dynamic, flow_line_zero, repl_result } => {
                    if !progress.frame_started {
                        let Some(&loaded_pos) = progress.loaded_by_id.get(&module_id) else {
                            return SliceResult::Failed(err_kind(0, "value", "internal error: module not loaded"));
                        };
                        let loaded = &progress.loaded[loaded_pos];
                        let checkpoint = self.module_init_checkpoint(module_id);
                        let (proto_id, proto_base, proto_len) = match self.vm_compile_unit(&loaded.stmts, module_id, repl_result, dynamic, flow_line_zero) {
                            Ok(range) => range,
                            Err(err) => {
                                self.rollback_module_compile(module_id, &checkpoint);
                                return SliceResult::Failed(err);
                            }
                        };
                        let checkpoint = self.finish_module_init_checkpoint(checkpoint, proto_base, proto_len);
                        let frame = match self.vm_root_core_frame(proto_id, module_id) {
                            Ok(frame) => frame,
                            Err(err) => {
                                self.rollback_module_compile(module_id, &checkpoint);
                                return SliceResult::Failed(err);
                            }
                        };
                        if let Some(env) = self.loader.modules.get_mut(module_id) {
                            env.init_checkpoint = Some(checkpoint);
                            env.body_started = true;
                        }
                        self.vm_frames.push(frame);
                        progress.frame_started = true;
                    }
                    match self.vm_run_segment(base) {
                        SliceResult::Finished(value) => {
                            progress.frame_started = false;
                            if let Some(env) = self.loader.modules.get_mut(module_id) {
                                env.body_started = false;
                                env.init_checkpoint = None;
                            }
                            progress.result = value;
                            progress.pos += 1;
                        }
                        SliceResult::Suspended => return SliceResult::Suspended,
                        SliceResult::Failed(err) => {
                            if module_id == 0 {
                                if let Some(env) = self.loader.modules.get_mut(0) {
                                    env.body_started = false;
                                    env.init_checkpoint = None;
                                }
                            }
                            return SliceResult::Failed(err);
                        }
                    }
                }
                InitStep::Freeze { module_id } => {
                    if let Err(err) = self.freeze_exports(module_id) {
                        if let Some(env) = self.loader.modules.get_mut(module_id) {
                            env.body_started = false;
                            env.init_checkpoint = None;
                        }
                        return SliceResult::Failed(err);
                    }
                    if let Some(env) = self.loader.modules.get_mut(module_id) {
                        env.body_started = false;
                        env.init_checkpoint = None;
                    }
                    progress.pos += 1;
                }
            }
        }
    }

    /// Create the root task for a module-initialization step sequence
    /// and drive the isolate to its completion (SPEC 6.7/10.7).
    pub(in crate::interpreter) fn vm_drive_module_init(&mut self, loaded: Vec<crate::interpreter::LoadedModule>, steps: Vec<InitStep>) -> IResult<Value> {
        let loaded_by_id = crate::interpreter::loaded_module_index(&loaded);
        let handle = self.vm_make_task(TaskKind::ModuleInit, true);
        let key = Self::vm_task_key_of(&handle);
        {
            let runtime = self.vm_task_runtime(key);
            runtime.borrow_mut().init = Some(ModuleInitProgress { loaded, loaded_by_id, steps, pos: 0, frame_started: false, result: Value::None });
            // Reuse the just-fetched handle for the enqueue.
            self.vm_enqueue_runtime(key, &runtime);
        }
        self.vm_drive_scheduler(key)
    }

    /// Linearize dependency-first initialization (SPEC 9.5) into steps:
    /// each dependency expands (run + freeze), then binds into its
    /// importer, before the importer's own run step.
    pub(in crate::interpreter) fn expand_module_init_steps(
        &self,
        loaded: &mut [crate::interpreter::LoadedModule],
        by_id: &HashMap<usize, usize>,
        target_id: usize,
        steps: &mut Vec<InitStep>,
        planned: &mut HashSet<usize>,
    ) {
        if self.loader.modules[target_id].initialized || planned.contains(&target_id) {
            return;
        }
        let Some(&pos) = by_id.get(&target_id) else { return };
        planned.insert(target_id);
        // Move this module's decls into their Bind steps instead of
        // cloning the decl list to recurse. Callers validate before
        // planning and the drive reads only `stmts` from `loaded`,
        // so visited modules' decl lists are left empty here.
        let decls = std::mem::take(&mut loaded[pos].decls);
        for decl in decls {
            let dep_id = decl.dep_id.expect("resolved import dependency");
            self.expand_module_init_steps(loaded, by_id, dep_id, steps, planned);
            steps.push(InitStep::Bind { importer: target_id, decl });
        }
        steps.push(InitStep::Run { module_id: target_id, dynamic: false, flow_line_zero: target_id == 0, repl_result: false });
        steps.push(InitStep::Freeze { module_id: target_id });
    }

    pub(in crate::interpreter) fn module_init_steps(&self, loaded: &mut [crate::interpreter::LoadedModule], target_id: usize) -> Vec<InitStep> {
        let mut steps = Vec::new();
        let mut planned = HashSet::new();
        let by_id = crate::interpreter::loaded_module_index(loaded);
        self.expand_module_init_steps(loaded, &by_id, target_id, &mut steps, &mut planned);
        steps
    }
}
