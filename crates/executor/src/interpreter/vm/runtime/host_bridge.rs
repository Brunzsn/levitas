//! Host-operation bridge: host waker registration, polling, async host/native
//! task creation, host wake draining.

use super::*;
use levitas_core::host::BoxedHostOp;

/// What an async host-operation task invokes when it starts (SPEC 10.6).
/// Arguments/receiver are ordinary evaluated values captured at the call
/// site (ordinary evaluation order already ran); the producer runs with a
/// live host context and may keep retained `Value` handles in the pending
/// operation's isolate-thread-owned state until completion/cancel/drop.
pub(crate) enum HostOpStart {
    Native { func: Rc<NativeFnVal>, args: Vec<Value>, line: usize },
    HostMethod { receiver: Value, method: String, args: Vec<Value>, line: usize },
}

/// A pending host operation attached to a suspended task (SPEC 10.6):
/// the owned operation plus the waker/generation for waking its task
/// exactly once per generation. Stale wakes (generation mismatch, op
/// already gone) are ignored by the scheduler.
pub(crate) struct PendingHostOp {
    pub op: BoxedHostOp,
    pub waker: HostWaker,
    pub generation: u64,
    pub line: usize,
    /// Evaluated receiver/args retained for failed-module escape scans. The
    /// opaque host operation may keep script values alive until it completes.
    pub captured_values: Vec<Value>,
}

impl Interpreter {
    /// Detach a waker from the configured driver, if any (SPEC 10.6).
    pub(in crate::interpreter) fn vm_unregister_host_waker(&self, waker: &HostWaker) {
        if let Some(driver) = &self.host_async_driver {
            driver.unregister_waker(waker);
        }
    }

    /// Poll the pending host operation of `key` once (SPEC 10.6): the
    /// operation is taken out of its runtime first, so no engine locks
    /// or borrows are held across `poll`. `poll` receives a live
    /// `HostOpContext` carrying the engine host bridge, so a pending
    /// operation may call back into script code on the isolate thread
    /// under the normal native reentrancy rule.
    /// An unmasked pending cancellation is delivered here: cancel,
    /// unregister, drop, resume cancelled. Shielded tasks poll normally.
    pub(in crate::interpreter) fn vm_poll_host_op(&mut self, runtime: &Rc<RefCell<TaskRuntime>>) -> SliceResult {
        // The caller fetched this task's handle once; the
        // operation is still taken out before any poll so no borrow
        // is held across it.
        let pending = runtime.borrow_mut().host_op.take();
        let Some(mut pending) = pending else {
            return SliceResult::Failed(err_kind(0, "task", "internal error: host-operation task resumed without a pending operation"));
        };
        let line = pending.line;
        self.apply_external_cancel();
        if Self::vm_runtime_unmasked_pending(runtime) {
            pending.op.cancel();
            self.vm_unregister_host_waker(&pending.waker);
            drop(pending);
            return SliceResult::Failed(Self::vm_cancelled_error(line));
        }
        let driver = self.host_async_driver.clone();
        let waker = pending.waker.clone();
        let polled = {
            let mut host = self.host_context(line);
            let mut context = HostOpContext::with_host(waker, driver, &mut host);
            pending.op.poll(&mut context)
        };
        match polled {
            Poll::Ready(Ok(value)) => {
                self.vm_unregister_host_waker(&pending.waker);
                drop(pending);
                self.register_cells_deep(&value);
                self.host_return_safepoint();
                SliceResult::Finished(value)
            }
            Poll::Ready(Err(e)) => {
                self.vm_unregister_host_waker(&pending.waker);
                drop(pending);
                SliceResult::Failed(host_err(line, &e))
            }
            Poll::Pending => {
                // poll may have re-entered the engine (through HostContext)
                // and requested cancellation of this task while the pending
                // op was temporarily taken out of the runtime. Re-check
                // before re-arming so that request is delivered instead of
                // stranding the scheduler waiting for a wake that may never
                // come.
                if Self::vm_runtime_unmasked_pending(runtime) {
                    pending.op.cancel();
                    self.vm_unregister_host_waker(&pending.waker);
                    drop(pending);
                    return SliceResult::Failed(Self::vm_cancelled_error(line));
                }
                runtime.borrow_mut().host_op = Some(pending);
                SliceResult::Suspended
            }
        }
    }

    /// Start a lazy async host-operation task (SPEC 10.6): check for an
    /// unmasked pending cancellation before invoking the producer, run
    /// the producer once with a normal `HostContext` (it may call back
    /// into script while no runtime borrow is held), then complete on a
    /// ready result or attach the pending operation and poll it once
    /// (with a live host context, like any later poll).
    pub(in crate::interpreter) fn vm_run_host_op_start(&mut self, key: usize, runtime: &Rc<RefCell<TaskRuntime>>, start: HostOpStart) -> SliceResult {
        let line = match &start {
            HostOpStart::Native { line, .. } => *line,
            HostOpStart::HostMethod { line, .. } => *line,
        };
        let captured_values = match &start {
            HostOpStart::Native { args, .. } => args.clone(),
            HostOpStart::HostMethod { receiver, args, .. } => {
                let mut values = Vec::with_capacity(args.len() + 1);
                values.push(receiver.clone());
                values.extend(args.iter().cloned());
                values
            }
        };
        self.apply_external_cancel();
        if Self::vm_runtime_unmasked_pending(runtime) {
            return SliceResult::Failed(Self::vm_cancelled_error(line));
        }
        let started = match &start {
            HostOpStart::Native { func, args, .. } => {
                let mut ctx = self.host_context(line);
                func.start_async(&mut ctx, args)
            }
            HostOpStart::HostMethod { receiver, method, args, .. } => {
                let host = match receiver {
                    Value::Host(h) => h.clone(),
                    _ => return SliceResult::Failed(err_kind(line, "host", "async host method receiver is not a host value")),
                };
                let mut ctx = self.host_context(line);
                host.start_async_method(&mut ctx, method, args)
            }
        };
        drop(start);
        match started {
            Err(e) => SliceResult::Failed(host_err(line, &e)),
            Ok(AsyncNativeStart::Ready(Ok(value))) => {
                self.register_cells_deep(&value);
                self.host_return_safepoint();
                SliceResult::Finished(value)
            }
            Ok(AsyncNativeStart::Ready(Err(e))) => SliceResult::Failed(host_err(line, &e)),
            Ok(AsyncNativeStart::Pending(op)) => {
                self.apply_external_cancel();
                if Self::vm_runtime_unmasked_pending(runtime) {
                    let mut op = op;
                    op.cancel();
                    drop(op);
                    return SliceResult::Failed(Self::vm_cancelled_error(line));
                }
                let generation = self.next_host_op_generation;
                self.next_host_op_generation += 1;
                let queue = self.host_wakes.clone();
                let external_queue = self.external_queue.clone();
                // Unified cross-thread wake discipline (SPEC 10.6/10.7):
                // besides recording the host wake, bump the external
                // queue generation so a scheduler blocked in
                // `wait_for_change_since` wakes for host completions
                // exactly as it does for isolate completions/cancels.
                let waker = HostWaker::from_fn(move || {
                    queue.push(key, generation);
                    external_queue.notify_all();
                });
                let pending = PendingHostOp {
                    op,
                    waker,
                    generation,
                    line,
                    captured_values,
                };
                runtime.borrow_mut().host_op = Some(pending);
                self.vm_poll_host_op(runtime)
            }
        }
    }

    /// Move wakes fired from any thread into the FIFO ready queue
    /// (SPEC 10.6/6.7): stale generations and completed tasks are
    /// ignored, and each task is enqueued at most once.
    pub(in crate::interpreter) fn vm_drain_host_wakes(&mut self) {
        for (key, generation) in self.host_wakes.take_all() {
            // One fetch per wake: the generation/state check
            // and the requeue share the woken task's handle.
            let Some(runtime) = self.vm_task_runtime_opt(key) else { continue };
            let valid = {
                let t = runtime.borrow();
                !matches!(t.state, TaskState::Completed)
                    && t.host_op.as_ref().map(|p| p.generation == generation).unwrap_or(false)
            };
            if valid {
                self.vm_enqueue_runtime(key, &runtime);
            }
        }
    }

    /// Whether any task is suspended on a pending host operation (and
    /// can therefore still make progress when a wake arrives).
    pub(in crate::interpreter) fn vm_has_pending_host_ops(&self) -> bool {
        self.tasks.values().any(|r| matches!(r.try_borrow().map(|t| t.host_op.is_some()), Ok(true)))
    }

    /// Create the unstarted lazy task for an async native function call
    /// (SPEC 10.6): arity/keyword checks already ran at the call site;
    /// the producer runs only when this task starts.
    pub(in crate::interpreter) fn engine_make_async_native_task(
        &mut self,
        func: Rc<NativeFnVal>,
        args: Vec<Value>,
        line: usize,
    ) -> Value {
        self.vm_make_task(TaskKind::HostOp(HostOpStart::Native { func, args, line }), false)
    }

    /// Create the unstarted lazy task for an async host-method call
    /// (SPEC 10.6): arity/closed checks already ran at the call site;
    /// the producer runs only when this task starts.
    pub(in crate::interpreter) fn engine_make_async_host_method_task(
        &mut self,
        receiver: Value,
        method: String,
        args: Vec<Value>,
        line: usize,
    ) -> Value {
        self.vm_make_task(TaskKind::HostOp(HostOpStart::HostMethod { receiver, method, args, line }), false)
    }
}
