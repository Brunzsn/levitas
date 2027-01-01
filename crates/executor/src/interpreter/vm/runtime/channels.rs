//! VM channel operations: send/receive snapshot execution, snapshot
//! materialization, wait-outcome mapping, and std.channel method dispatch.

use super::*;

/// Result of executing a freshly started channel operation
/// (SPEC 10.7): an immediate task outcome, or a core wait token
/// the task suspends on.
pub(in crate::interpreter) enum ChannelStart {
    Immediate(Result<Value, RuntimeError>),
    Waiting(WaitToken),
}

/// One task-held external reference to a shared channel core (SPEC
/// 10.7). Lazy std.channel operation kinds and suspended channel
/// waits hold the core directly (not through a heap `Value::Channel`
/// wrapper, whose single external reference is charged when the
/// wrapper is created), so the holder itself must charge one external
/// reference and release it exactly once when that holder goes away.
/// Without the charge the creating wrapper could die and the channel
/// graph sweep would close/sweep the channel out from under a live
/// task before the lazy operation starts or while a completed wait's
/// outcome still needs the core for a front-requeue.
pub(crate) struct ChargedChannel {
    shared: Option<Arc<ChannelShared>>,
}

impl ChargedChannel {
    /// Charge one external reference for a task-held channel core.
    pub(in crate::interpreter) fn new(shared: Arc<ChannelShared>) -> Self {
        shared.add_external_ref();
        ChargedChannel { shared: Some(shared) }
    }

    /// The held channel core. The holder's charge keeps it alive until
    /// `release` (or drop) runs.
    pub(in crate::interpreter) fn shared(&self) -> &Arc<ChannelShared> {
        self.shared.as_ref().expect("charged channel not yet released")
    }

    /// Release the charge exactly once, returning true when it reached
    /// external zero (the caller's signal to sweep the channel graph).
    pub(in crate::interpreter) fn release(&mut self) -> bool {
        match self.shared.take() {
            Some(shared) => shared.release_external_ref().reached_zero,
            None => false,
        }
    }
}

impl Drop for ChargedChannel {
    fn drop(&mut self) {
        // Backstop for teardown paths that drop a holder without
        // reporting the sweep signal: release the charge exactly once.
        if let Some(shared) = self.shared.take() {
            let _ = shared.release_external_ref();
        }
    }
}

/// A task suspended on a std.channel operation (SPEC 10.7): the core
/// `WaitToken` for the registered single-endpoint wait. Holding the
/// token keeps the core waiter entry live; dropping the last token
/// cancels the wait without consuming a message. The channel core is
/// held with its own charged external reference for the whole wait so
/// a wake resumption that fails to materialize a received snapshot can
/// front-requeue it with exact edge rollback (SPEC 10.7 atomic
/// transfer) instead of losing the message, even if the creating
/// wrapper died and every core waiter entry has already been removed.
/// `line` is the method-call line, used for cancellation and
/// send-on-closed errors at resumption.
pub(crate) struct ChannelWait {
    pub token: WaitToken,
    pub line: usize,
    /// True for a send wait (completes with none), false for receive.
    pub send: bool,
    /// The waited-on channel core with a charged external reference.
    pub channel: ChargedChannel,
}

impl Interpreter {
    /// Execute a started std.channel send (SPEC 10.7): unmasked
    /// pending cancellation fails before anything is built,
    /// committed, or enqueued; the value is transferred into a core
    /// snapshot (every send, even within one isolate); then the
    /// atomic registration commits, closes, or suspends FIFO.
    pub(in crate::interpreter) fn vm_execute_channel_send(&mut self, runtime: &Rc<RefCell<TaskRuntime>>, channel: &Arc<ChannelShared>, value: Value, line: usize) -> ChannelStart {
        // Cancellation checks read the caller's already-fetched
        // handle, re-read after each external-cancel
        // application exactly as the key-based checks did.
        self.apply_external_cancel();
        if Self::vm_runtime_unmasked_pending(runtime) {
            return ChannelStart::Immediate(Err(Self::vm_cancelled_error(line)));
        }
        let resolver = crate::interpreter::ChannelTransferResolver::for_build(self.id);
        let snapshot = match TransferSnapshot::from_value_with(&value, &resolver) {
            Ok(snapshot) => snapshot,
            Err(e) => return ChannelStart::Immediate(Err(host_err(line, &e))),
        };
        // Register snapshot channel targets with the graph (weak
        // entries only; core registration manages edge counts).
        for target in snapshot.channel_handles() {
            self.channel_graph().register(&target);
        }
        self.apply_external_cancel();
        let cancelled = Self::vm_runtime_unmasked_pending(runtime);
        match channel.try_send(snapshot, cancelled) {
            Ok(TrySend::Committed) => ChannelStart::Immediate(Ok(Value::None)),
            Ok(TrySend::Waiting(token)) => ChannelStart::Waiting(token),
            Err(ChannelOpError::Cancelled) => ChannelStart::Immediate(Err(Self::vm_cancelled_error(line))),
            Err(ChannelOpError::SendOnClosed) => {
                ChannelStart::Immediate(Err(err_kind(line, "channel", SEND_ON_CLOSED_CHANNEL_MESSAGE)))
            }
            Err(e) => ChannelStart::Immediate(Err(host_err(line, &e.to_host_error()))),
        }
    }

    /// Execute a started std.channel receive (SPEC 10.7) with
    /// materialize-before-commit: the head message is peeked and
    /// materialized WITHOUT consuming it, so a materialization
    /// failure (e.g. a host Transfer restore error) errors this
    /// task while the message stays queued -- never lost, never
    /// reordered, edges unconverted. On success the real pop
    /// recognizes the same snapshot by id and delivers the
    /// already-materialized graph; a cross-isolate race that pops
    /// a different snapshot falls back to materializing the popped
    /// one, front-requeueing it on failure.
    pub(in crate::interpreter) fn vm_execute_channel_receive(&mut self, runtime: &Rc<RefCell<TaskRuntime>>, channel: &Arc<ChannelShared>, line: usize) -> ChannelStart {
        self.apply_external_cancel();
        if Self::vm_runtime_unmasked_pending(runtime) {
            return ChannelStart::Immediate(Err(Self::vm_cancelled_error(line)));
        }
        let mut peek_materialized: Option<(u64, Value)> = None;
        if let Some(peeked) = channel.peek_receive_snapshot() {
            match self.vm_materialize_snapshot_value(&peeked, line) {
                Ok(value) => peek_materialized = Some((peeked.id(), value)),
                Err(e) => return ChannelStart::Immediate(Err(e)),
            }
        }
        self.apply_external_cancel();
        let cancelled = Self::vm_runtime_unmasked_pending(runtime);
        match channel.try_receive(cancelled) {
            Ok(TryReceive::Received(snapshot)) => {
                if let Some((_peek_id, value)) = peek_materialized.filter(|(id, _)| *id == snapshot.id()) {
                    self.note_values_deep(&value);
                    ChannelStart::Immediate(Ok(levitas_core::value::recv_result_record(false, value)))
                } else {
                    match self.vm_materialize_snapshot_value(&snapshot, line) {
                        Ok(value) => {
                            self.note_values_deep(&value);
                            ChannelStart::Immediate(Ok(levitas_core::value::recv_result_record(false, value)))
                        }
                        Err(e) => {
                            channel.requeue_received_snapshot(snapshot);
                            ChannelStart::Immediate(Err(e))
                        }
                    }
                }
            }
            Ok(TryReceive::ClosedEmpty) => ChannelStart::Immediate(Ok(Self::channel_closed_empty())),
            Ok(TryReceive::Waiting(token)) => ChannelStart::Waiting(token),
            Err(ChannelOpError::Cancelled) => ChannelStart::Immediate(Err(Self::vm_cancelled_error(line))),
            Err(e) => ChannelStart::Immediate(Err(host_err(line, &e.to_host_error()))),
        }
    }

    pub(in crate::interpreter) fn channel_closed_empty() -> Value {
        levitas_core::value::recv_result_record(true, Value::None)
    }

    /// Materialize one received snapshot into a detached
    /// destination value through this isolate's channel resolver
    /// (fresh cells/types/functions; host policies). No registry
    /// noting happens here: callers note the delivered value only
    /// after commit is certain, so a discarded peek materialization
    /// never tracks wrappers whose external reference was never
    /// charged by a delivery conversion.
    pub(in crate::interpreter) fn vm_materialize_snapshot_value(&mut self, snapshot: &TransferSnapshot, line: usize) -> IResult<Value> {
        let resolver = self
            .channel_materialize_resolver(snapshot)
            .map_err(|e| host_err(line, &e))?;
        snapshot.materialize(&resolver).map_err(|e| host_err(line, &e))
    }

    /// Translate a completed channel wait outcome into the task's
    /// result (SPEC 10.7): committed sends complete none, received
    /// snapshots materialize into `RecvResult { done: false, value }`
    /// (failures front-requeue the snapshot with exact edge rollback,
    /// then error), closed-empty yields `RecvResult { done: true, value: none }`,
    /// closed sends and cancellations raise their exact catchable errors.
    pub(in crate::interpreter) fn vm_channel_outcome_result(&mut self, send: bool, channel: Option<&Arc<ChannelShared>>, outcome: Option<WaitOutcome>, line: usize) -> Result<Value, RuntimeError> {
        match outcome {
            Some(WaitOutcome::Sent { .. }) if send => Ok(Value::None),
            Some(WaitOutcome::Sent { .. }) => Err(Self::vm_cancelled_error(line)),
            Some(WaitOutcome::Received { snapshot, .. }) => {
                match self.vm_materialize_snapshot_value(&snapshot, line) {
                    Ok(value) => {
                        self.note_values_deep(&value);
                        Ok(levitas_core::value::recv_result_record(false, value))
                    }
                    Err(e) => {
                        if let Some(channel) = channel {
                            channel.requeue_received_snapshot(snapshot);
                        }
                        Err(e)
                    }
                }
            }
            Some(WaitOutcome::ClosedEmpty { .. }) => Ok(Self::channel_closed_empty()),
            Some(WaitOutcome::SendClosed { .. }) => Err(err_kind(line, "channel", SEND_ON_CLOSED_CHANNEL_MESSAGE)),
            Some(WaitOutcome::Cancelled) | None => Err(Self::vm_cancelled_error(line)),
        }
    }

    /// vm_method_call interception for std.channel methods (SPEC
    /// 7.1/10.7): send/receive build lazy unstarted operation tasks
    /// holding the shared handle (and the argument, whose transfer
    /// snapshot is built when the task starts); close() is the
    /// synchronous shared-handle exception -- no mutable place, any
    /// binding kind, idempotent -- followed by the guarded graph
    /// sweep. Arity/keyword rules are the uniform method rules
    /// (keywords were rejected by the caller paths); copy() never
    /// reaches here.
    pub(in crate::interpreter) fn vm_channel_method(&mut self, receiver: &Value, id: MethodId, method: &str, args: &[Value], line: usize) -> IResult<Value> {
        let shared = receiver.as_channel_shared().expect("channel receiver");
        self.note_channel_value(receiver);
        match id {
            MethodId::Send => {
                arity("send()", args, &[1], line)?;
                Ok(self.vm_make_task(TaskKind::ChannelSend { channel: ChargedChannel::new(shared), value: args[0].clone(), line }, false))
            }
            MethodId::Receive => {
                arity("receive()", args, &[0], line)?;
                Ok(self.vm_make_task(TaskKind::ChannelReceive { channel: ChargedChannel::new(shared), line }, false))
            }
            MethodId::Close => {
                arity("close()", args, &[0], line)?;
                shared.close();
                self.vm_drain_channel_wakes();
                self.collect_channel_graph();
                Ok(Value::None)
            }
            _ => Err(err_kind(line, "type", format!("channel has no method '{}'", method))),
        }
    }
}
