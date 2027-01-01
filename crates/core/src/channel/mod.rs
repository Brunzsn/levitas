//! Thread-safe channel core state machine, atomic multi-endpoint waiter
//! registration, and channel-graph bookkeeping (SPEC 10.7, 6.7).
//!
//! This module is the pure-core engine behind `ChannelShared` (see
//! `crate::value`). It deliberately knows nothing about executors,
//! isolates, tasks, or `std.channel`: a runtime drives it through
//! `register_wait` (the atomic multi-endpoint primitive) or the
//! single-endpoint `try_send`/`try_receive` wrappers, suspends the
//! waiting task on the returned `WaitToken`, and resumes it with the
//! token's `WaitOutcome` when the token completes. Blocking helpers
//! (`send_blocking`/`receive_blocking`) exist for synchronous core
//! callers and tests.
//!
//! State machine (per channel, all under one `Mutex`):
//! - capacity is exact: `0` is rendezvous (a send commits only when a
//!   receiver consumes its snapshot), positive `n` holds at most `n`
//!   buffered snapshots (send waits while full). No unbounded channel.
//! - `queue`: FIFO buffered `TransferSnapshot`s (committed sends).
//! - `senders`/`receivers`: FIFO waiting entries. A waiting sender
//!   holds its transferred snapshot; a waiting receiver holds only its
//!   completion token. Invariants maintained by `pump_locked` after
//!   every mutation: buffered messages are delivered to waiting
//!   receivers FIFO before any sender is promoted, a full buffer frees
//!   exactly one slot per receive and promotes the head sender, and a
//!   rendezvous pairs head sender with head receiver. A token never
//!   matches its own send entry to its own receive entry.
//! - `closed`: no further send commits; buffered messages still drain
//!   FIFO, then receivers observe closed-empty. A Reserved front
//!   receiver defers buffered drain and closed-empty completion (all
//!   waiters stay queued) until its token resolves and cleanup pumps
//!   the closed channel. Waiting senders fail with `send on closed
//!   channel` (kind `"channel"`).
//! - cancellation is a caller-supplied flag/hook checked before any
//!   commit or registration: a cancelled operation enqueues and
//!   consumes nothing. Cancelling a waiting operation removes its
//!   entries and drops its snapshot; an already-committed operation
//!   stays committed. The request itself is sticky runtime state; the
//!   runtime re-applies it at later cancellation points.
//!
//! Atomic multi-endpoint registration: `register_wait` locks every
//! involved channel in a fixed order (by inner-allocation address),
//! evaluates all endpoints under those locks, and either commits
//! exactly one immediately-ready endpoint, returns a terminal
//! closed/empty outcome, or registers the live endpoints as one token.
//! Losing endpoints are never registered (or, when a token completed
//! on one channel races entries on others, are logically removed:
//! completion makes them stale, pumps prune stale fronts, and the
//! completing operation runs a one-channel-at-a-time cleanup pass).
//! Cross-channel commit races are decided by token reservation: a
//! pump reserves a token (Pending -> Reserved) *before* popping the
//! entry or message it would complete with, and only the reserver
//! stores the outcome (Reserved -> Completed) under the token lock.
//! A pump that loses the reservation leaves every queued/waiting
//! snapshot untouched, so no message is ever lost or reordered by a
//! losing endpoint; cleanup then pumps each channel it cleaned so
//! pairs unblocked by stale-entry removal still match. A reservation
//! rollback that returns a token to Pending without completing it
//! schedules deferred pumps of every channel the token joined, so
//! entries retained there (e.g. on a closed channel) are revisited.
//!
//! Channel graph: every channel counts external references (handles
//! held by isolate heaps/frames/registers and in-progress roots; a
//! fresh channel starts at 1 for its creating handle, a waiting entry
//! holds one more while registered) and incoming internal references
//! (distinct queued/waiting snapshots, in any channel, whose
//! `channel_handles()` include this channel). Snapshot enqueue adds
//! internal edges; delivery to a receiver converts them to external
//! references; dropping a snapshot without delivery (cancel, close,
//! sweep, losing-endpoint removal) releases them. Edge adjustments
//! made by channel operations are *deferred* to the post-lock phase
//! and applied under each target channel's own lock (one at a time),
//! marked in-flight from pop time, so they are atomic with respect
//! to the guarded sweep's revalidation under that lock.
//! `ChannelGraph` marks from externally referenced channels
//! following `internal_channel_handles()` edges, then sweeps
//! each candidate only after revalidating under all candidate
//! locks simultaneously (no external refs, no waiters, nothing
//! in flight, internal count exactly the edges enumerated from
//! the remaining sweepable candidate set). Refused candidates keep
//! their outgoing snapshots alive, so refusal propagates through
//! recorded candidate edges (fixed point) before any clear. In-flight
//! edge claims are synchronized atomically with the sweep reservation
//! in each channel's edge-state word, so a claim raised after the
//! sweep's counter classification still refuses its channel.
//!
//! Fixed lock ordering (never inverted anywhere in this module):
//! 1. `ChannelGraph` registry lock — never held while locking a
//!    channel (the live list is copied out first).
//! 2. Channel state locks, in ascending inner-allocation address when
//!    more than one is taken. Single-channel operations take one.
//! 3. `WaitInner` outcome/waker locks and atomics — leaf locks: no
//!    channel lock is ever acquired while holding one, and waker
//!    wakeups, snapshot drops, and cross-channel stale-entry cleanup
//!    are deferred until after all channel locks are released.
//! Deferred edges then take their *target* lock one at a time
//! (never nested), which is what synchronizes them with the guarded
//! sweep. Waker wakeups, snapshot drops, cross-channel cleanup, and
//! pumps scheduled by a non-completing reservation rollback are
//! likewise deferred until after all channel locks are released and
//! run one lock at a time.
//! Collection therefore never races a mutating operation on a
//! channel being swept: sweeping revalidates and clears under that
//! channel's own lock.

use crate::host::HostError;
use crate::transfer::TransferSnapshot;
use crate::value::{ChannelShared, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::task::Waker;

/// Exact message for a send that cannot commit (SPEC 10.7).
pub const SEND_ON_CLOSED_CHANNEL_MESSAGE: &str = "send on closed channel";
/// Exact message for the cooperative-cancellation error (SPEC 6.7).
pub const TASK_CANCELLED_MESSAGE: &str = "task cancelled";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl ChannelShared {
    /// Read-only snapshot of messages currently queued, held by waiting
    /// senders, or already delivered to waiting receivers but not yet
    /// consumed from their wait tokens. Used by the executor to detect
    /// module-bound values that escaped into shared channel state before
    /// discarding a failed module.
    pub fn queued_snapshots(&self) -> Vec<TransferSnapshot> {
        let (mut out, receiver_tokens): (Vec<TransferSnapshot>, Vec<Arc<WaitInner>>) = {
            let state = lock(&self.inner.state);
            let mut out: Vec<TransferSnapshot> = state.queue.iter().cloned().collect();
            for sender in &state.senders {
                out.push(sender.snapshot.clone());
            }
            let tokens = state
                .receivers
                .iter()
                .map(|receiver| receiver.token.clone())
                .collect();
            (out, tokens)
        };
        for token in receiver_tokens {
            if let Some(snapshot) = token.pending_received_snapshot() {
                out.push(snapshot);
            }
        }
        out
    }
}

fn atomic_inc(counter: &AtomicU64) -> u64 {
    counter.fetch_add(1, SeqCst) + 1
}

fn atomic_dec(counter: &AtomicU64) -> u64 {
    let mut current = counter.load(SeqCst);
    loop {
        let next = current.saturating_sub(1);
        match counter.compare_exchange_weak(current, next, SeqCst, SeqCst) {
            Ok(_) => return next,
            Err(observed) => current = observed,
        }
    }
}

/// Errors a channel operation can report before it commits/registers
/// (SPEC 6.7/10.7). `kind()`/`message()` are the exact script-facing
/// data; `to_host_error()`/`to_value()` convert for a runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelOpError {
    /// Send on a channel closed before the send committed:
    /// kind `"channel"`, message `send on closed channel`.
    SendOnClosed,
    /// Unmasked pending cancellation delivered before commit:
    /// kind `"cancelled"`, message `task cancelled`.
    Cancelled,
    /// `register_wait` was given no endpoints.
    EmptyWait,
}

impl ChannelOpError {
    pub fn kind(&self) -> &'static str {
        match self {
            ChannelOpError::SendOnClosed => "channel",
            ChannelOpError::Cancelled => "cancelled",
            ChannelOpError::EmptyWait => "value",
        }
    }
    pub fn message(&self) -> &'static str {
        match self {
            ChannelOpError::SendOnClosed => SEND_ON_CLOSED_CHANNEL_MESSAGE,
            ChannelOpError::Cancelled => TASK_CANCELLED_MESSAGE,
            ChannelOpError::EmptyWait => "channel wait requires at least one endpoint",
        }
    }
    pub fn to_host_error(&self) -> HostError {
        HostError::new(self.kind(), self.message())
    }
    /// The catchable Levitas error value for this failure.
    pub fn to_value(&self) -> Value {
        Value::error(self.kind(), self.message())
    }
}

impl std::fmt::Display for ChannelOpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind(), self.message())
    }
}
impl std::error::Error for ChannelOpError {}

/// Terminal outcome of a completed wait registration. `endpoint_index`
/// is the position of the winning endpoint in the slice passed to
/// `register_wait` (always `0` for the single-endpoint wrappers).
#[derive(Debug)]
pub enum WaitOutcome {
    /// The send endpoint committed (buffered or handed to a receiver).
    Sent { endpoint_index: usize },
    /// The receive endpoint consumed this snapshot atomically with the
    /// send commit that produced it. Materializing it converts its
    /// channel handles to external references in the destination heap.
    Received {
        endpoint_index: usize,
        snapshot: TransferSnapshot,
    },
    /// The receive endpoint observed the channel closed and drained.
    ClosedEmpty { endpoint_index: usize },
    /// The send endpoint found the channel closed before committing.
    SendClosed { endpoint_index: usize },
    /// The waiting operation was cancelled before committing.
    Cancelled,
}

impl WaitOutcome {
    pub fn endpoint_index(&self) -> Option<usize> {
        match self {
            WaitOutcome::Sent { endpoint_index }
            | WaitOutcome::Received { endpoint_index, .. }
            | WaitOutcome::ClosedEmpty { endpoint_index }
            | WaitOutcome::SendClosed { endpoint_index } => Some(*endpoint_index),
            WaitOutcome::Cancelled => None,
        }
    }
    /// The script error this outcome carries, if any.
    pub fn channel_error(&self) -> Option<ChannelOpError> {
        match self {
            WaitOutcome::SendClosed { .. } => Some(ChannelOpError::SendOnClosed),
            WaitOutcome::Cancelled => Some(ChannelOpError::Cancelled),
            _ => None,
        }
    }
    /// The snapshot carried by a `Received` outcome.
    pub fn into_snapshot(self) -> Option<TransferSnapshot> {
        match self {
            WaitOutcome::Received { snapshot, .. } => Some(snapshot),
            _ => None,
        }
    }
}

/// Result of `register_wait`: the wait completed atomically during
/// registration, or the caller now holds a token to suspend on.
#[derive(Debug)]
pub enum WaitRegistration {
    Completed(WaitOutcome),
    Waiting(WaitToken),
}

impl WaitRegistration {
    pub fn is_waiting(&self) -> bool {
        matches!(self, WaitRegistration::Waiting(_))
    }
    pub fn token(&self) -> Option<&WaitToken> {
        match self {
            WaitRegistration::Waiting(token) => Some(token),
            WaitRegistration::Completed(_) => None,
        }
    }
    pub fn into_completed(self) -> Option<WaitOutcome> {
        match self {
            WaitRegistration::Completed(outcome) => Some(outcome),
            WaitRegistration::Waiting(_) => None,
        }
    }
}

/// Result of a single-endpoint `try_send` that did not fail outright.
#[derive(Debug)]
pub enum TrySend {
    Committed,
    Waiting(WaitToken),
}

/// Result of a single-endpoint `try_receive` that did not fail outright.
#[derive(Debug)]
pub enum TryReceive {
    Received(TransferSnapshot),
    ClosedEmpty,
    Waiting(WaitToken),
}

/// One endpoint of `register_wait`: send a transferred snapshot on a
/// channel, or receive the next message from a channel.
pub enum WaitEndpoint {
    Send {
        channel: Arc<ChannelShared>,
        snapshot: TransferSnapshot,
    },
    Receive {
        channel: Arc<ChannelShared>,
    },
}

impl WaitEndpoint {
    pub fn send(channel: &Arc<ChannelShared>, snapshot: TransferSnapshot) -> Self {
        WaitEndpoint::Send {
            channel: channel.clone(),
            snapshot,
        }
    }
    pub fn receive(channel: &Arc<ChannelShared>) -> Self {
        WaitEndpoint::Receive {
            channel: channel.clone(),
        }
    }
    pub fn channel(&self) -> &Arc<ChannelShared> {
        match self {
            WaitEndpoint::Send { channel, .. } | WaitEndpoint::Receive { channel } => channel,
        }
    }
}


mod graph;
mod state;
mod wait;

pub use graph::*;
pub use wait::*;
pub(crate) use state::*;

impl ChannelShared {
    pub fn is_closed(&self) -> bool {
        lock(&self.inner.state).closed
    }
    pub fn is_swept(&self) -> bool {
        lock(&self.inner.state).swept
    }
    /// Handles held by isolate heaps/frames/registers/in-progress
    /// roots, plus one per currently-registered waiter entry.
    pub fn external_ref_count(&self) -> u64 {
        self.inner.external_refs.load(SeqCst)
    }
    /// Distinct queued/waiting snapshots (in any channel) holding a
    /// strong handle to this channel.
    pub fn internal_ref_count(&self) -> u64 {
        self.inner.internal_refs.load(SeqCst)
    }
    /// Record one more external handle (e.g. materializing this
    /// channel into a heap, or a waiting task taking its handle).
    /// Returns the new count.
    pub fn add_external_ref(&self) -> u64 {
        // Under the state lock so the guarded sweep's revalidation
        // (external == 0 under the same lock) is atomic against this.
        let _guard = lock(&self.inner.state);
        atomic_inc(&self.inner.external_refs)
    }
    /// Release one external handle. Reaching zero is the runtime's
    /// signal to run channel-graph collection.
    pub fn release_external_ref(&self) -> ExternalRefRelease {
        let remaining = {
            let _guard = lock(&self.inner.state);
            atomic_dec(&self.inner.external_refs)
        };
        ExternalRefRelease {
            remaining,
            reached_zero: remaining == 0,
        }
    }

    fn internal_targets_locked(state: &ChannelState) -> Vec<Arc<ChannelShared>> {
        let mut out: Vec<Arc<ChannelShared>> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::new();
        for snapshot in state
            .queue
            .iter()
            .chain(state.senders.iter().map(|sender| &sender.snapshot))
        {
            // Borrowed distinct handles: clone an Arc only when this
            // channel first references that target (no strong-count
            // churn for discarded duplicates).
            for target in snapshot.channel_handle_refs() {
                if seen.insert(Arc::as_ptr(target) as usize) {
                    out.push(target.clone());
                }
            }
        }
        out
    }

    /// Distinct channels referenced by this channel's queued and
    /// waiting snapshots — its outgoing internal edges for marking.
    pub fn internal_channel_handles(&self) -> Vec<Arc<ChannelShared>> {
        let state = lock(&self.inner.state);
        Self::internal_targets_locked(&state)
    }

    /// Lock-once graph snapshot for the collector.
    pub fn graph_snapshot(&self) -> ChannelGraphSnapshot {
        let state = lock(&self.inner.state);
        ChannelGraphSnapshot {
            external_refs: self.inner.external_refs.load(SeqCst),
            internal_refs: self.inner.internal_refs.load(SeqCst),
            capacity: self.capacity,
            closed: state.closed,
            swept: state.swept,
            queued: state.queue.len(),
            waiting_senders: state.senders.len(),
            waiting_receivers: state.receivers.len(),
            internal_targets: Self::internal_targets_locked(&state),
        }
    }

    pub fn queued_count(&self) -> usize {
        lock(&self.inner.state).queue.len()
    }
    pub fn waiting_sender_count(&self) -> usize {
        lock(&self.inner.state).senders.len()
    }
    pub fn waiting_receiver_count(&self) -> usize {
        lock(&self.inner.state).receivers.len()
    }

    /// Idempotent close (SPEC 10.7): returns true only for the call
    /// that transitioned the channel. Buffered messages remain
    /// deliverable FIFO; waiting receivers then observe closed-empty
    /// and waiting senders fail with `send on closed channel`.
    pub fn close(&self) -> bool {
        let mut effects = Effects::default();
        let newly_closed = {
            let mut state = lock(&self.inner.state);
            let closed = close_locked(&self.inner, self.capacity, &mut state, &mut effects);
            self.inner.changed.notify_all();
            closed
        };
        finish_effects(effects);
        newly_closed
    }

    /// Deterministic *unconditional* clear of this channel's
    /// queued/waiting snapshots: releases their internal edges, drops
    /// the snapshots, wakes any waiters with the closed outcomes, and
    /// marks the channel swept so later sends fail closed and
    /// receives observe closed-empty. Collector sweeps of channels
    /// that must be proven unreachable should use the guarded
    /// `sweep_if_unreachable` path (via `ChannelGraph`) instead;
    /// this entry point is for explicit teardown where the caller
    /// has already established unreachability.
    pub fn sweep(&self) -> ChannelSweepReport {
        let mut effects = Effects::default();
        let report = {
            let mut state = lock(&self.inner.state);
            // Explicit teardown bypasses the guarded reservation, but
            // still commits the atomic swept marker so post-sweep edge
            // claims see the channel as permanently swept and only
            // increment the paired in-flight count.
            self.inner.mark_swept_unconditionally();
            let report = clear_locked(&self.inner, &mut state, &mut effects);
            self.inner.changed.notify_all();
            report
        };
        finish_effects(effects);
        report
    }

    /// Single-channel guarded sweep: revalidates
    /// unreachability *under this channel's lock* and only then
    /// clears, atomically with respect to every operation that takes
    /// the same lock (waiter registration/removal, external-ref
    /// add/release, deferred edge application, public edge helpers).
    /// Refuses (returns `None`, channel untouched) when any live
    /// claim appeared since the mark phase: external refs nonzero,
    /// waiters present, a delivery conversion still in flight, or an
    /// internal-ref count differing from
    /// `expected_internal_from_candidates` (the edges into this
    /// channel enumerated from the unreachable candidate set — a
    /// mismatch means a new edge arrived from outside the set, e.g.
    /// a concurrent enqueue or an in-flight delivery from a live
    /// channel, so this channel may be reachable after all). The
    /// channel's edge-state word is then atomically reserved for the
    /// sweep, so a lock-free in-flight claim raised after these checks
    /// fails the reservation and the channel is left untouched.
    pub fn sweep_if_unreachable(
        &self,
        expected_internal_from_candidates: u64,
    ) -> Option<ChannelSweepReport> {
        let mut effects = Effects::default();
        let report = {
            let mut state = lock(&self.inner.state);
            let still_unreachable = !state.swept
                && self.inner.external_refs.load(SeqCst) == 0
                && self.inner.in_flight_edges.load(SeqCst) == 0
                && state.senders.is_empty()
                && state.receivers.is_empty()
                && self.inner.internal_refs.load(SeqCst) == expected_internal_from_candidates;
            if !still_unreachable {
                return None;
            }
            // Atomically reserve against concurrent lock-free edge
            // claims; a claim that landed after the checks above makes
            // the reservation fail, and claims that arrive after it is
            // held wait for the commit/abort decision below.
            if !self.inner.reserve_for_sweep() {
                return None;
            }
            self.inner.commit_sweep();
            let report = clear_locked(&self.inner, &mut state, &mut effects);
            self.inner.changed.notify_all();
            report
        };
        finish_effects(effects);
        Some(report)
    }

    /// Single-endpoint `try_send` through the multi-wait engine:
    /// commits if capacity/receiver available, else registers a
    /// waiting sender holding `snapshot`. `cancelled` (unmasked
    /// pending cancellation) fails before anything is enqueued.
    ///
    /// Graph protection for channels referenced by `snapshot`
    /// starts at this call's entry claim. Before entry, the caller
    /// — e.g. an executor task frame holding the send value and
    /// its wrapper's external reference — is the in-progress root
    /// keeping those targets alive (SPEC 10.7).
    pub fn try_send(
        &self,
        snapshot: TransferSnapshot,
        cancelled: bool,
    ) -> Result<TrySend, ChannelOpError> {
        let raw = vec![RawEndpoint::from_self(self, RawKind::Send(snapshot))];
        match register_wait_inner(raw, cancelled)? {
            WaitRegistration::Completed(WaitOutcome::Sent { .. }) => Ok(TrySend::Committed),
            WaitRegistration::Completed(outcome) => Err(outcome
                .channel_error()
                .expect("completed send outcome is sent, closed, or cancelled")),
            WaitRegistration::Waiting(token) => Ok(TrySend::Waiting(token)),
        }
    }

    /// Single-endpoint `try_receive` through the multi-wait engine.
    pub fn try_receive(&self, cancelled: bool) -> Result<TryReceive, ChannelOpError> {
        let raw = vec![RawEndpoint::from_self(self, RawKind::Receive)];
        match register_wait_inner(raw, cancelled)? {
            WaitRegistration::Completed(WaitOutcome::Received { snapshot, .. }) => {
                Ok(TryReceive::Received(snapshot))
            }
            WaitRegistration::Completed(WaitOutcome::ClosedEmpty { .. }) => {
                Ok(TryReceive::ClosedEmpty)
            }
            WaitRegistration::Completed(outcome) => Err(outcome
                .channel_error()
                .expect("completed receive outcome carries no other error")),
            WaitRegistration::Waiting(token) => Ok(TryReceive::Waiting(token)),
        }
    }

    /// Clone of the head message a receiver would consume next --
    /// the oldest buffered snapshot, else the head live waiting
    /// sender's snapshot (rendezvous) -- without popping it or
    /// converting any channel-graph edges. Lets an executor
    /// materialize-before-commit: if materialization fails the
    /// message stays queued (or with its waiting sender) untouched
    /// and unreordered; if it succeeds the real receive pops the
    /// same snapshot (recognizable by `TransferSnapshot::id`).
    /// Advisory only: concurrent receivers may consume the head
    /// first, in which case callers fall back to materializing the
    /// actually-popped snapshot (and `requeue_received_snapshot`
    /// on failure).
    pub fn peek_receive_snapshot(&self) -> Option<TransferSnapshot> {
        let state = lock(&self.inner.state);
        if let Some(snapshot) = state.queue.front() {
            return Some(snapshot.clone());
        }
        for entry in &state.senders {
            if entry.token.is_completed() {
                continue;
            }
            return Some(entry.snapshot.clone());
        }
        None
    }

    /// Roll back one delivered snapshot back to the FRONT of this
    /// channel's queue (SPEC 10.7 atomic transfer): the exact
    /// inverse of a delivery -- per distinct channel handle in the
    /// snapshot, the internal->external conversion is undone
    /// (internal +1, external -1) with in-flight claims raised
    /// first and settled under each target's own lock, so the
    /// guarded sweep stands down throughout and edge counts return
    /// to their pre-delivery values. The snapshot then pumps to any
    /// waiting receivers FIFO. Used when a receiver materialized
    /// a popped snapshot and materialization failed: the message
    /// is neither lost nor reordered (it predates everything
    /// queued behind it; a transient over-capacity length is the
    /// restored message itself).
    pub fn requeue_received_snapshot(&self, snapshot: TransferSnapshot) {
        for target in snapshot.channel_handles() {
            target.inner.raise_in_flight_claim();
            let _guard = lock(&target.inner.state);
            atomic_inc(&target.inner.internal_refs);
            atomic_dec(&target.inner.external_refs);
            target.inner.release_in_flight_claim();
        }
        let mut effects = Effects::default();
        {
            let mut state = lock(&self.inner.state);
            state.queue.push_front(snapshot);
            pump_locked(&self.inner, self.capacity, &mut state, &mut effects);
            self.inner.changed.notify_all();
        }
        finish_effects(effects);
    }

    /// Blocking send for synchronous callers: registers through the
    /// same engine and waits its token. Not for executor threads.
    pub fn send_blocking(&self, snapshot: TransferSnapshot) -> Result<(), ChannelOpError> {
        match self.try_send(snapshot, false)? {
            TrySend::Committed => Ok(()),
            TrySend::Waiting(token) => match token.wait_blocking() {
                Some(WaitOutcome::Sent { .. }) => Ok(()),
                Some(outcome) => Err(outcome.channel_error().unwrap_or(ChannelOpError::Cancelled)),
                None => Err(ChannelOpError::Cancelled),
            },
        }
    }

    /// Blocking receive for synchronous callers. `Ok(None)` is
    /// closed-and-drained (`[false, none]` at the script surface).
    pub fn receive_blocking(&self) -> Result<Option<TransferSnapshot>, ChannelOpError> {
        match self.try_receive(false)? {
            TryReceive::Received(snapshot) => Ok(Some(snapshot)),
            TryReceive::ClosedEmpty => Ok(None),
            TryReceive::Waiting(token) => match token.wait_blocking() {
                Some(WaitOutcome::Received { snapshot, .. }) => Ok(Some(snapshot)),
                Some(WaitOutcome::ClosedEmpty { .. }) => Ok(None),
                Some(outcome) => Err(outcome.channel_error().unwrap_or(ChannelOpError::Cancelled)),
                None => Err(ChannelOpError::Cancelled),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;

    fn snap_int(n: i64) -> TransferSnapshot {
        TransferSnapshot::from_value(&Value::int(n)).expect("snapshot")
    }

    fn snap_value(value: &Value) -> TransferSnapshot {
        TransferSnapshot::from_value(value).expect("snapshot")
    }

    /// Drive one production pump pass on a partner channel and finish
    /// all deferred effects. Regression tests use this on the partner
    /// that performs the rollback; they never pump the closed target
    /// channel manually.
    fn drive_partner_pump(channel: &Arc<ChannelShared>) {
        let mut effects = Effects::default();
        {
            let mut state = lock(&channel.inner.state);
            pump_locked(&channel.inner, channel.capacity, &mut state, &mut effects);
        }
        finish_effects(effects);
    }

    /// A Reserved front receiver (its multi-wait token is being
    /// completed via another channel) must block bounded sends from
    /// overflowing the buffer and immediate receives from bypassing
    /// it. Reservation is forced directly here to deterministically
    /// reproduce the transient state a cross-channel pump creates.
    #[test]
    fn reserved_front_receiver_blocks_bounded_overflow_and_receive_bypass() {
        let a = Arc::new(ChannelShared::new_with_capacity(1, 1));
        let b = Arc::new(ChannelShared::new_with_capacity(2, 0));
        let token = match register_wait(
            vec![WaitEndpoint::receive(&a), WaitEndpoint::receive(&b)],
            false,
        )
        .expect("register")
        {
            WaitRegistration::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        assert!(
            token.inner.try_reserve(),
            "simulate other-channel pump claiming the token"
        );

        // First bounded send fits (queue 0 -> 1) and commits; the pump
        // cannot deliver into the Reserved receiver, so it stays queued.
        assert!(matches!(
            a.try_send(snap_int(1), false),
            Ok(TrySend::Committed)
        ));
        assert_eq!(a.queued_count(), 1);

        // Second bounded send must wait behind the full buffer — never
        // push past capacity just because a receiver entry exists.
        let overflowed_sender = match a.try_send(snap_int(2), false).expect("send 2") {
            TrySend::Waiting(token) => token,
            TrySend::Committed => {
                panic!("bounded send overflowed capacity behind Reserved receiver")
            }
        };
        assert_eq!(
            a.queued_count(),
            1,
            "queued_count must never exceed capacity"
        );

        // An immediate receive must not bypass the Reserved receiver.
        let behind_receiver = match a.try_receive(false).expect("receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("receive bypassed Reserved front receiver: {other:?}"),
        };
        assert_eq!(a.queued_count(), 1);

        // Roll the reservation back and cancel the multi-wait token:
        // cleanup pumps a, delivering 1 to the receiver behind it and
        // promoting the waiting sender's 2 into the freed slot (FIFO).
        token.inner.release_reservation();
        assert!(matches!(token.cancel(), UnregisterOutcome::Removed));
        match behind_receiver.take_completion() {
            Some(WaitOutcome::Received { snapshot, .. }) => {
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(1)
                );
            }
            other => panic!("expected Received(1), got {other:?}"),
        }
        match overflowed_sender.take_completion() {
            Some(WaitOutcome::Sent { endpoint_index: 0 }) => {}
            other => panic!("expected Sent, got {other:?}"),
        }
        assert_eq!(a.queued_count(), 1);
        match a.try_receive(false).expect("receive 2") {
            TryReceive::Received(snapshot) => {
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(2)
                );
            }
            other => panic!("expected immediate 2, got {other:?}"),
        }
        assert_eq!(a.external_ref_count(), 1);
        assert_eq!(b.external_ref_count(), 1);
    }

    /// Issue 241: closing a channel whose front receiver is Reserved
    /// (claimed by another endpoint of a multi-wait token) must not
    /// complete receivers behind it closed-empty while buffered
    /// messages remain. Once the reservation resolves through the other
    /// endpoint, cleanup removes the stale front and the closed channel
    /// drains its buffered messages FIFO, then closes the rest empty.
    #[test]
    fn close_with_reserved_front_delivers_buffered_messages_fifo() {
        let a = Arc::new(ChannelShared::new_with_capacity(101, 2));
        let b = Arc::new(ChannelShared::new_with_capacity(102, 0));
        let reserved = match register_wait(
            vec![WaitEndpoint::receive(&a), WaitEndpoint::receive(&b)],
            false,
        )
        .expect("register")
        {
            WaitRegistration::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        assert!(
            reserved.inner.try_reserve(),
            "simulate another-channel pump claiming the token"
        );

        // Buffer two messages while the front receiver is Reserved: the
        // pump cannot deliver into it, so both stay queued.
        assert!(matches!(
            a.try_send(snap_int(1), false),
            Ok(TrySend::Committed)
        ));
        assert!(matches!(
            a.try_send(snap_int(2), false),
            Ok(TrySend::Committed)
        ));
        assert_eq!(a.queued_count(), 2);

        // Receivers behind the Reserved front and a sender behind the
        // full buffer register (in FIFO order).
        let first_behind = match a.try_receive(false).expect("receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected Waiting behind Reserved front, got {other:?}"),
        };
        let second_behind = match a.try_receive(false).expect("receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected second Waiting, got {other:?}"),
        };
        let blocked_sender = match a.try_send(snap_int(3), false).expect("send") {
            TrySend::Waiting(token) => token,
            other => panic!("expected Waiting sender, got {other:?}"),
        };

        assert!(a.close());
        assert_eq!(a.waiting_sender_count(), 0);
        match blocked_sender.take_completion() {
            Some(WaitOutcome::SendClosed { endpoint_index: 0 }) => {}
            other => panic!("expected SendClosed, got {other:?}"),
        }
        assert_eq!(
            a.queued_count(),
            2,
            "buffered messages must stay queued behind the Reserved front"
        );
        assert_eq!(
            a.waiting_receiver_count(),
            3,
            "Reserved front and both followers remain registered"
        );
        assert!(
            !first_behind.is_completed() && !second_behind.is_completed(),
            "receivers behind a Reserved front must not close empty while messages are buffered"
        );
        assert_eq!(
            a.external_ref_count(),
            4,
            "three waiter holds plus the creating handle"
        );

        // The other endpoint's pump completes the Reserved token: its
        // completion cleanup removes the stale entry here and pumps this
        // closed channel, draining messages FIFO to the waiting
        // receivers before any of them observes closed-empty.
        let mut effects = Effects::default();
        let stored = store_reserved_outcome(
            &reserved.inner,
            WaitOutcome::Received {
                endpoint_index: 1,
                snapshot: snap_int(99),
            },
            &mut effects,
        );
        assert!(matches!(stored, StoreResult::Stored));
        finish_effects(effects);
        match reserved.take_completion() {
            Some(WaitOutcome::Received {
                endpoint_index,
                snapshot,
            }) => {
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(99)
                );
                assert_eq!(endpoint_index, 1);
            }
            other => panic!("expected Received on other endpoint, got {other:?}"),
        }
        match first_behind.take_completion() {
            Some(WaitOutcome::Received { snapshot, .. }) => {
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(1)
                );
            }
            other => panic!("expected Received(1), got {other:?}"),
        }
        match second_behind.take_completion() {
            Some(WaitOutcome::Received { snapshot, .. }) => {
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(2)
                );
            }
            other => panic!("expected Received(2), got {other:?}"),
        }
        assert_eq!(a.queued_count(), 0);
        assert_eq!(a.waiting_receiver_count(), 0);
        assert_eq!(a.external_ref_count(), 1);
        assert_eq!(b.external_ref_count(), 1);
    }

    /// Issue 241 follow-up: a multi-wait token [Send(B), Receive(A)]
    /// owned by a closed channel A is Reserved by B's pump while A
    /// closes (retaining its A receiver entry). B's pump then pairs it
    /// with an abandoned receiver and rolls the token back to Pending
    /// without completing it. The rollback must schedule deferred pumps
    /// of every channel the token joined, so A's retained front waiter
    /// observes ClosedEmpty without anyone pumping A manually.
    #[test]
    fn close_with_reserved_front_empty_rollback_completes_after_partner_pump() {
        let a = Arc::new(ChannelShared::new_with_capacity(103, 1));
        let b = Arc::new(ChannelShared::new_with_capacity(104, 0));

        // A partner receiver on B is Reserved purely so the multi-wait
        // token [Send(B), Receive(A)] registers as live instead of
        // matching immediately.
        let partner_receiver = match b.try_receive(false).expect("partner receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected partner Waiting, got {other:?}"),
        };
        assert!(partner_receiver.inner.try_reserve());
        let reserved = match register_wait(
            vec![
                WaitEndpoint::send(&b, snap_int(5)),
                WaitEndpoint::receive(&a),
            ],
            false,
        )
        .expect("register")
        {
            WaitRegistration::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        let follower = match a.try_receive(false).expect("follower receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected follower Waiting, got {other:?}"),
        };

        // Simulate B's pump claiming the token while A closes: A's
        // close retains the token's Reserved receiver entry (and the
        // pending follower closes empty), since no reservation rollback
        // path has run yet.
        assert!(reserved.inner.try_reserve());
        assert!(a.close());
        match follower.take_completion() {
            Some(WaitOutcome::ClosedEmpty { endpoint_index: 0 }) => {}
            other => panic!("expected follower ClosedEmpty, got {other:?}"),
        }
        assert_eq!(a.waiting_receiver_count(), 1);
        assert_eq!(
            a.external_ref_count(),
            2,
            "Reserved waiter hold retained until its wait resolves"
        );
        assert!(!reserved.is_completed());

        // Arrange the production rollback state on partner B: both the
        // partner receiver and the multi-wait token are Pending; the
        // receiver is abandoned, so B's pump rollback releases the
        // non-abandoned sender token back to Pending without completing
        // it. Only the partner pump (and its deferred effects) runs
        // below; the closed channel A is never pumped manually.
        reserved.inner.release_reservation();
        partner_receiver.inner.release_reservation();
        set_abandoned(&partner_receiver.inner);
        drive_partner_pump(&b);

        match partner_receiver.take_completion() {
            Some(WaitOutcome::Cancelled) => {}
            other => panic!("expected partner receiver Cancelled, got {other:?}"),
        }
        match reserved.take_completion() {
            Some(WaitOutcome::ClosedEmpty { endpoint_index: 1 }) => {}
            other => panic!("expected reserved waiter ClosedEmpty(1), got {other:?}"),
        }
        assert_eq!(a.waiting_receiver_count(), 0);
        assert_eq!(a.external_ref_count(), 1);
        assert_eq!(b.waiting_receiver_count(), 0);
        assert_eq!(b.waiting_sender_count(), 0);
        assert_eq!(b.external_ref_count(), 1);
    }

    /// Issue 241 follow-up: same reserved rollback path with buffered
    /// messages retained on the closed channel. The deferred pump after
    /// the partner rollback must deliver the buffered messages FIFO to
    /// the pending front waiter and follower, then close the remaining
    /// follower empty, without any manual pump of the closed channel.
    #[test]
    fn close_with_reserved_front_buffered_rollback_drains_after_partner_pump() {
        let a = Arc::new(ChannelShared::new_with_capacity(107, 2));
        let b = Arc::new(ChannelShared::new_with_capacity(108, 0));

        let partner_receiver = match b.try_receive(false).expect("partner receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected partner Waiting, got {other:?}"),
        };
        assert!(partner_receiver.inner.try_reserve());
        let reserved = match register_wait(
            vec![
                WaitEndpoint::send(&b, snap_int(99)),
                WaitEndpoint::receive(&a),
            ],
            false,
        )
        .expect("register")
        {
            WaitRegistration::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        let first_behind = match a.try_receive(false).expect("first follower") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected first follower Waiting, got {other:?}"),
        };
        let second_behind = match a.try_receive(false).expect("second follower") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected second follower Waiting, got {other:?}"),
        };

        // Claim the multi-wait token, then buffer two messages while A
        // is still open: the Reserved front stops delivery.
        assert!(reserved.inner.try_reserve());
        assert!(matches!(
            a.try_send(snap_int(1), false),
            Ok(TrySend::Committed)
        ));
        assert!(matches!(
            a.try_send(snap_int(2), false),
            Ok(TrySend::Committed)
        ));
        assert!(a.close());

        assert_eq!(a.queued_count(), 2);
        assert_eq!(a.waiting_receiver_count(), 3);
        assert!(
            !reserved.is_completed()
                && !first_behind.is_completed()
                && !second_behind.is_completed(),
            "close must not close waiters empty while buffered messages remain"
        );

        // Drive the non-completing rollback through B's pump only.
        reserved.inner.release_reservation();
        partner_receiver.inner.release_reservation();
        set_abandoned(&partner_receiver.inner);
        drive_partner_pump(&b);

        match partner_receiver.take_completion() {
            Some(WaitOutcome::Cancelled) => {}
            other => panic!("expected partner receiver Cancelled, got {other:?}"),
        }
        match reserved.take_completion() {
            Some(WaitOutcome::Received {
                endpoint_index,
                snapshot,
            }) => {
                assert_eq!(endpoint_index, 1);
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(1)
                );
            }
            other => panic!("expected front waiter Received(1), got {other:?}"),
        }
        match first_behind.take_completion() {
            Some(WaitOutcome::Received {
                endpoint_index,
                snapshot,
            }) => {
                assert_eq!(endpoint_index, 0);
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(2)
                );
            }
            other => panic!("expected first follower Received(2), got {other:?}"),
        }
        match second_behind.take_completion() {
            Some(WaitOutcome::ClosedEmpty { endpoint_index: 0 }) => {}
            other => panic!("expected second follower ClosedEmpty, got {other:?}"),
        }
        assert_eq!(a.queued_count(), 0);
        assert_eq!(a.waiting_receiver_count(), 0);
        assert_eq!(a.external_ref_count(), 1);
        assert_eq!(b.waiting_receiver_count(), 0);
        assert_eq!(b.waiting_sender_count(), 0);
        assert_eq!(b.external_ref_count(), 1);
    }

    /// Issue 241 follow-up: close must retain a Reserved sender entry
    /// (and its snapshot/internal edge) instead of dropping it when
    /// complete_token cannot reserve it. After the same partner-pump
    /// rollback returns the token to Pending, the deferred pump must
    /// fail the sender closed with SendClosed and release its snapshot.
    #[test]
    fn close_with_reserved_sender_delivers_send_closed_after_partner_pump() {
        let a = Arc::new(ChannelShared::new_with_capacity(109, 0));
        let b = Arc::new(ChannelShared::new_with_capacity(110, 0));
        let target = Arc::new(ChannelShared::new_with_capacity(111, 1));
        let held = Value::channel_with_shared(target.clone());

        let partner_receiver = match b.try_receive(false).expect("partner receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected partner Waiting, got {other:?}"),
        };
        assert!(partner_receiver.inner.try_reserve());
        let reserved = match register_wait(
            vec![
                WaitEndpoint::send(&a, snap_value(&held)),
                WaitEndpoint::send(&b, snap_int(2)),
            ],
            false,
        )
        .expect("register")
        {
            WaitRegistration::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        assert_eq!(target.internal_ref_count(), 1);
        assert_eq!(a.external_ref_count(), 2);

        // Claim the token while A closes: close retains its Reserved
        // sender entry, snapshot, and external-reference hold.
        assert!(reserved.inner.try_reserve());
        assert!(a.close());
        assert_eq!(
            a.waiting_sender_count(),
            1,
            "Reserved sender entry must stay registered"
        );
        assert_eq!(
            a.external_ref_count(),
            2,
            "Reserved sender hold retained until its reservation resolves"
        );
        assert_eq!(
            target.internal_ref_count(),
            1,
            "Reserved sender snapshot edge retained"
        );
        assert!(!reserved.is_completed());

        // Drive the non-completing rollback through B's pump only.
        reserved.inner.release_reservation();
        partner_receiver.inner.release_reservation();
        set_abandoned(&partner_receiver.inner);
        drive_partner_pump(&b);

        match partner_receiver.take_completion() {
            Some(WaitOutcome::Cancelled) => {}
            other => panic!("expected partner receiver Cancelled, got {other:?}"),
        }
        match reserved.take_completion() {
            Some(WaitOutcome::SendClosed { endpoint_index }) => {
                assert_eq!(endpoint_index, 0, "closed sender endpoint is A's");
            }
            other => panic!("expected SendClosed(0), got {other:?}"),
        }
        assert_eq!(a.waiting_sender_count(), 0);
        assert_eq!(a.external_ref_count(), 1);
        assert_eq!(b.waiting_sender_count(), 0);
        assert_eq!(b.waiting_receiver_count(), 0);
        assert_eq!(b.external_ref_count(), 1);
        assert_eq!(
            target.internal_ref_count(),
            0,
            "SendClosed drops the retained snapshot and releases its edge"
        );
    }

    #[test]
    fn guarded_sweep_revalidates_external_waiter_and_internal_count() {
        let ch = Arc::new(ChannelShared::new_with_capacity(1, 1));
        // External reference present: refuse.
        assert!(ch.sweep_if_unreachable(0).is_none());
        assert!(!ch.is_swept());
        assert!(ch.release_external_ref().reached_zero);

        // A registered waiter (holds an external reference): refuse.
        let waiter = match ch.try_receive(false).expect("receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        assert!(ch.sweep_if_unreachable(0).is_none());
        assert!(!ch.is_swept());
        assert!(matches!(waiter.cancel(), UnregisterOutcome::Removed));

        // Internal-count mismatch (a self-edge arrived from outside
        // the prediction): refuse; matching prediction sweeps.
        let self_value = Value::channel_with_shared(ch.clone());
        assert!(matches!(
            ch.try_send(snap_value(&self_value), false),
            Ok(TrySend::Committed)
        ));
        assert_eq!(ch.internal_ref_count(), 1);
        assert!(ch.sweep_if_unreachable(0).is_none());
        assert!(!ch.is_swept());
        assert_eq!(ch.queued_count(), 1);
        let report = ch.sweep_if_unreachable(1).expect("matching count sweeps");
        assert_eq!(report.buffered_dropped, 1);
        assert!(ch.is_swept());
        assert_eq!(ch.internal_ref_count(), 0);
        assert_eq!(ch.queued_count(), 0);
    }

    #[test]
    fn guarded_sweep_refuses_while_delivery_in_flight() {
        let target = Arc::new(ChannelShared::new_with_capacity(2, 0));
        assert!(target.release_external_ref().reached_zero);
        let held = Value::channel_with_shared(target.clone());
        let snapshot = snap_value(&held);
        register_snapshot_internal_edges(&snapshot);
        assert_eq!(target.internal_ref_count(), 1);
        drop(snapshot);
        // Simulate a delivery pop whose conversion is deferred: the
        // target is still counted internal, plus one in flight.
        target.inner.raise_in_flight_claim();
        assert!(target.sweep_if_unreachable(1).is_none());
        assert!(!target.is_swept());
        target.inner.release_in_flight_claim();
        assert!(target.sweep_if_unreachable(1).is_some());
        assert!(target.is_swept());
    }

    /// Last-owner drop while a pump has the token Reserved marks it
    /// abandoned; when the reservation is released and a later pump
    /// re-reserves, stores, and must roll back, the token completes
    /// as Cancelled and no zombie entry blocks FIFO.
    #[test]
    fn abandoned_reserved_receiver_rolls_back_pump_and_completes_cancelled() {
        let a = Arc::new(ChannelShared::new_with_capacity(3, 0));
        let receiver_token = match a.try_receive(false).expect("receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        let receiver_inner = receiver_token.inner.clone();
        assert!(receiver_token.inner.try_reserve());
        // Sender waits behind the Reserved receiver (not pending).
        let sender_token = match a.try_send(snap_int(7), false).expect("send") {
            TrySend::Waiting(token) => token,
            other => panic!("expected sender Waiting, got {other:?}"),
        };
        assert_eq!(a.waiting_receiver_count(), 1);
        assert_eq!(a.waiting_sender_count(), 1);
        // Last owner drops during the Reserved window: abandonment only.
        drop(receiver_token);
        receiver_inner.release_reservation();
        // Pump re-reserves, pops both, finds abandonment at store
        // time, rolls back (entries + deferred edges restored), and
        // completes the receiver as Cancelled.
        {
            let mut effects = Effects::default();
            {
                let mut state = lock(&a.inner.state);
                pump_locked(&a.inner, 0, &mut state, &mut effects);
            }
            finish_effects(effects);
        }
        assert_eq!(
            a.waiting_receiver_count(),
            0,
            "abandoned entry must not zombify"
        );
        assert_eq!(
            a.waiting_sender_count(),
            1,
            "sender survives receiver rollback"
        );
        match receiver_inner.take_outcome() {
            Some(WaitOutcome::Cancelled) => {}
            other => panic!("expected Cancelled, got {other:?}"),
        }
        // Next receiver gets the sender's snapshot; sender completes.
        match a.try_receive(false).expect("receive") {
            TryReceive::Received(snapshot) => {
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(7)
                );
            }
            other => panic!("expected Received(7), got {other:?}"),
        }
        match sender_token.take_completion() {
            Some(WaitOutcome::Sent { endpoint_index: 0 }) => {}
            other => panic!("expected Sent, got {other:?}"),
        }
        assert_eq!(a.external_ref_count(), 1);
    }

    #[test]
    fn deferred_register_raises_in_flight_and_blocks_guarded_sweep() {
        let target = Arc::new(ChannelShared::new_with_capacity(4, 0));
        assert!(target.release_external_ref().reached_zero);
        let held = Value::channel_with_shared(target.clone());
        let snapshot = snap_value(&held);
        let mut effects = Effects::default();
        raise_registration_claims(&snapshot);
        defer_register_edges(&mut effects, &snapshot);
        assert_eq!(target.inner.in_flight_claim_count(), 1);
        assert_eq!(target.internal_ref_count(), 0, "deferred: not yet applied");
        // Candidate-only prediction (0): in-flight blocks the sweep.
        assert!(target.sweep_if_unreachable(0).is_none());
        assert!(!target.is_swept());
        apply_deferred_edges(std::mem::take(&mut effects.deferred_edges));
        assert_eq!(target.internal_ref_count(), 1);
        assert_eq!(target.inner.in_flight_claim_count(), 0);
        // Applied edge still mismatches a candidate-only prediction.
        assert!(target.sweep_if_unreachable(0).is_none());
        defer_release_edges(&mut effects, &snapshot);
        assert_eq!(target.inner.in_flight_claim_count(), 1);
        apply_deferred_edges(std::mem::take(&mut effects.deferred_edges));
        assert_eq!(target.internal_ref_count(), 0);
        assert_eq!(target.inner.in_flight_claim_count(), 0);
        assert!(target.sweep_if_unreachable(0).is_some());
        assert!(target.is_swept());
    }

    fn set_abandoned(token: &Arc<WaitInner>) {
        lock(&token.state).abandoned = true;
    }

    /// Sender abandoned at store time in the rendezvous pump: the
    /// receiver still gets the message, and the sender completes as
    /// Cancelled (stored while Reserved — a reserve-first completion
    /// would wedge it forever).
    #[test]
    fn abandoned_sender_in_rendezvous_pump_completes_cancelled() {
        let a = Arc::new(ChannelShared::new_with_capacity(5, 0));
        let receiver_token = match a.try_receive(false).expect("receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        let receiver_inner = receiver_token.inner.clone();
        assert!(receiver_token.inner.try_reserve());
        let sender_token = match a.try_send(snap_int(7), false).expect("send") {
            TrySend::Waiting(token) => token,
            other => panic!("expected sender Waiting, got {other:?}"),
        };
        let sender_inner = sender_token.inner.clone();
        set_abandoned(&sender_inner);
        receiver_inner.release_reservation();
        {
            let mut effects = Effects::default();
            {
                let mut state = lock(&a.inner.state);
                pump_locked(&a.inner, 0, &mut state, &mut effects);
            }
            finish_effects(effects);
        }
        match receiver_token.take_completion() {
            Some(WaitOutcome::Received { snapshot, .. }) => {
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(7)
                );
            }
            other => panic!("expected Received(7), got {other:?}"),
        }
        match sender_token.take_completion() {
            Some(WaitOutcome::Cancelled) => {}
            other => panic!("expected sender Cancelled (not wedged Reserved), got {other:?}"),
        }
        assert_eq!(a.waiting_receiver_count(), 0);
        assert_eq!(a.waiting_sender_count(), 0);
        assert_eq!(a.external_ref_count(), 1);
    }

    /// Sender abandoned at store time in bounded promotion: the
    /// just-promoted snapshot is withdrawn, the sender completes as
    /// Cancelled, and its other-channel (multi-wait) entry is cleaned.
    #[test]
    fn abandoned_sender_in_promotion_completes_cancelled_and_cleans_multiwait() {
        let a = Arc::new(ChannelShared::new_with_capacity(6, 1));
        let b = Arc::new(ChannelShared::new_with_capacity(7, 0));
        assert!(matches!(
            a.try_send(snap_int(1), false),
            Ok(TrySend::Committed)
        ));
        let sender_token = match register_wait(
            vec![
                WaitEndpoint::send(&a, snap_int(2)),
                WaitEndpoint::receive(&b),
            ],
            false,
        )
        .expect("register")
        {
            WaitRegistration::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        assert_eq!(b.waiting_receiver_count(), 1);
        set_abandoned(&sender_token.inner);
        // Receiving frees the slot and pumps promotion into the
        // abandoned-store rollback path.
        match a.try_receive(false).expect("receive") {
            TryReceive::Received(snapshot) => {
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(1)
                );
            }
            other => panic!("expected Received(1), got {other:?}"),
        }
        match sender_token.take_completion() {
            Some(WaitOutcome::Cancelled) => {}
            other => panic!("expected sender Cancelled (not wedged Reserved), got {other:?}"),
        }
        assert_eq!(
            a.queued_count(),
            0,
            "abandoned promotion snapshot withdrawn"
        );
        assert_eq!(a.waiting_sender_count(), 0);
        assert_eq!(
            b.waiting_receiver_count(),
            0,
            "multiwait loser entry cleaned"
        );
        assert_eq!(a.external_ref_count(), 1);
        assert_eq!(b.external_ref_count(), 1);
    }

    /// Both endpoints abandoned inside one rendezvous match: receiver
    /// rollback must also complete the restored sender as Cancelled
    /// instead of releasing it back to Pending as a zombie.
    #[test]
    fn simultaneous_abandonment_rolls_back_without_zombie() {
        let a = Arc::new(ChannelShared::new_with_capacity(8, 0));
        let receiver_token = match a.try_receive(false).expect("receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        let receiver_inner = receiver_token.inner.clone();
        assert!(receiver_token.inner.try_reserve());
        let sender_token = match a.try_send(snap_int(7), false).expect("send") {
            TrySend::Waiting(token) => token,
            other => panic!("expected sender Waiting, got {other:?}"),
        };
        let sender_inner = sender_token.inner.clone();
        set_abandoned(&receiver_inner);
        set_abandoned(&sender_inner);
        receiver_inner.release_reservation();
        {
            let mut effects = Effects::default();
            {
                let mut state = lock(&a.inner.state);
                pump_locked(&a.inner, 0, &mut state, &mut effects);
            }
            finish_effects(effects);
        }
        match receiver_inner.take_outcome() {
            Some(WaitOutcome::Cancelled) => {}
            other => panic!("expected receiver Cancelled, got {other:?}"),
        }
        match sender_token.take_completion() {
            Some(WaitOutcome::Cancelled) => {}
            other => panic!("expected sender Cancelled (not zombie Pending), got {other:?}"),
        }
        assert_eq!(a.waiting_receiver_count(), 0);
        assert_eq!(a.waiting_sender_count(), 0);
        assert_eq!(a.queued_count(), 0, "abandoned snapshot never delivered");
        // FIFO not wedged: a fresh pair completes normally.
        let sender2 = match a.try_send(snap_int(9), false).expect("send 9") {
            TrySend::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        match a.try_receive(false).expect("receive 9") {
            TryReceive::Received(snapshot) => {
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(9)
                );
            }
            other => panic!("expected Received(9), got {other:?}"),
        }
        match sender2.take_completion() {
            Some(WaitOutcome::Sent { endpoint_index: 0 }) => {}
            other => panic!("expected Sent, got {other:?}"),
        }
        assert_eq!(a.external_ref_count(), 1);
    }

    /// Direct-handoff abandonment: the registration claim is
    /// re-raised before deferred rollback (no zero window), then
    /// transfers to the waiting-sender registration.
    #[test]
    fn direct_handoff_abandonment_reraises_claim_and_waits() {
        let target = Arc::new(ChannelShared::new_with_capacity(9, 0));
        let a = Arc::new(ChannelShared::new_with_capacity(10, 0));
        let receiver_token = match a.try_receive(false).expect("receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        let receiver_inner = receiver_token.inner.clone();
        set_abandoned(&receiver_inner);
        let held = Value::list(vec![Value::channel_with_shared(target.clone())]);
        let sender_token = match a.try_send(snap_value(&held), false).expect("send") {
            TrySend::Waiting(token) => token,
            other => panic!("expected fallback Waiting sender, got {other:?}"),
        };
        assert_eq!(a.waiting_sender_count(), 1);
        assert_eq!(a.waiting_receiver_count(), 0, "abandoned receiver cleaned");
        assert_eq!(
            target.internal_ref_count(),
            1,
            "waiting sender edge registered"
        );
        assert_eq!(
            target.inner.in_flight_claim_count(),
            0,
            "claims settled after apply"
        );
        match receiver_inner.take_outcome() {
            Some(WaitOutcome::Cancelled) => {}
            other => panic!("expected receiver Cancelled, got {other:?}"),
        }
        match a.try_receive(false).expect("drain") {
            TryReceive::Received(snapshot) => {
                assert_eq!(snapshot.materialize_default().expect("materialize"), held);
            }
            other => panic!("expected Received(held), got {other:?}"),
        }
        match sender_token.take_completion() {
            Some(WaitOutcome::Sent { endpoint_index: 0 }) => {}
            other => panic!("expected Sent, got {other:?}"),
        }
        assert_eq!(target.internal_ref_count(), 0);
        assert_eq!(target.external_ref_count(), 2);
    }

    /// Multi-endpoint registration at scale is exact: registering a
    /// live wait over thousands of endpoints and cancelling it leaves
    /// no waiter entries or external references behind, and a
    /// committable endpoint reports its exact index and payload.
    #[test]
    fn multiwait_registration_at_scale_is_exact() {
        const LARGE: usize = 4096;

        let channels: Vec<Arc<ChannelShared>> = (0..LARGE)
            .map(|id| Arc::new(ChannelShared::new_with_capacity(1000 + id as u64, 1)))
            .collect();

        // Register an all-live multi-receive wait over all channels
        // (empty channels, no committable or terminal endpoint), then
        // cancel it.
        let registration = register_wait(
            channels.iter().map(WaitEndpoint::receive).collect(),
            false,
        )
        .expect("register wait");
        let token = match registration {
            WaitRegistration::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        assert!(matches!(token.cancel(), UnregisterOutcome::Removed));

        // Cancellation left no waiter entries or external references
        // behind on any channel...
        for channel in &channels {
            assert_eq!(channel.waiting_receiver_count(), 0);
            assert_eq!(channel.external_ref_count(), 1);
        }

        // ...and the committable winner at the last endpoint reports
        // its exact endpoint index and payload.
        let last = LARGE - 1;
        assert!(matches!(
            channels[last].try_send(snap_int(47), false),
            Ok(TrySend::Committed)
        ));
        let outcome = register_wait(channels.iter().map(WaitEndpoint::receive).collect(), false)
            .expect("register wait")
            .into_completed()
            .expect("last endpoint committable");
        match outcome {
            WaitOutcome::Received {
                endpoint_index,
                snapshot,
            } => {
                assert_eq!(endpoint_index, last);
                assert_eq!(
                    snapshot.materialize_default().expect("materialize"),
                    Value::int(47)
                );
            }
            other => panic!("expected Received from last endpoint, got {other:?}"),
        }
        assert_eq!(channels[last].external_ref_count(), 1);
    }

    /// Channel-graph sweep at scale handles a large unreachable cycle
    /// exactly: every channel queues messages referencing the next
    /// channel in the cycle, and one sweep reports exact counts and
    /// leaves no channel registered or internally referenced.
    #[test]
    fn channel_graph_sweep_at_scale_sweeps_cycles() {
        const LARGE: usize = 4096;
        const MESSAGES: usize = 2;

        // A registered cycle: each channel queues MESSAGES snapshots
        // referencing the next channel, then every creation
        // external reference is released, so the whole cycle is one
        // unreachable candidate set with N*MESSAGES buffered
        // snapshots and internal edges.
        let build_cycle =
            |n: usize, messages: usize, id_base: u64| -> (ChannelGraph, Vec<Arc<ChannelShared>>) {
                let graph = ChannelGraph::new();
                let channels: Vec<Arc<ChannelShared>> = (0..n)
                    .map(|index| {
                        Arc::new(ChannelShared::new_with_capacity(
                            id_base + index as u64,
                            messages,
                        ))
                    })
                    .collect();
                for channel in &channels {
                    graph.register(channel);
                }
                for (index, channel) in channels.iter().enumerate() {
                    let target = &channels[(index + 1) % n];
                    for message in 0..messages {
                        let held = Value::list(vec![
                            Value::int(message as i64),
                            Value::channel_with_shared(target.clone()),
                        ]);
                        assert!(matches!(
                            channel.try_send(snap_value(&held), false),
                            Ok(TrySend::Committed)
                        ));
                    }
                }
                for channel in &channels {
                    assert!(channel.release_external_ref().reached_zero);
                }
                (graph, channels)
            };

        let (graph, channels) = build_cycle(LARGE, MESSAGES, 900_000);
        let report = graph.sweep_unreachable();
        assert_eq!(report.channels_swept, LARGE);
        assert_eq!(report.buffered_dropped, LARGE * MESSAGES);
        assert_eq!(report.internal_edges_released, LARGE * MESSAGES);
        assert_eq!(report.waiting_senders_dropped, 0);
        assert_eq!(report.waiting_receivers_dropped, 0);
        for channel in &channels {
            assert!(channel.is_swept());
            assert_eq!(channel.internal_ref_count(), 0);
        }
        assert_eq!(graph.registered_count(), 0);

        // Exact deterministic end state on a fresh cycle, including
        // no leaked strong references once the test handles drop.
        let (graph, channels) = build_cycle(128, 3, 700_000);
        let weaks: Vec<_> = channels
            .iter()
            .map(|channel| Arc::downgrade(channel))
            .collect();
        let report = graph.sweep_unreachable();
        assert_eq!(report.channels_swept, 128);
        assert_eq!(report.buffered_dropped, 384);
        assert_eq!(report.internal_edges_released, 384);
        assert_eq!(graph.registered_count(), 0);
        drop(channels);
        for weak in &weaks {
            assert!(weak.upgrade().is_none(), "swept cycle leaked a strong ref");
        }
    }

    /// Graph-level guarded revalidation: a candidate cycle whose
    /// channels gain in-flight delivery claims (simulated directly,
    /// as in the single-channel guarded tests) is refused under
    /// the candidate locks, untouched; once the claims settle the
    /// same sweep sweeps the whole cycle with exact counts.
    #[test]
    fn graph_sweep_refuses_candidates_with_in_flight_edges() {
        let graph = ChannelGraph::new();
        let a = Arc::new(ChannelShared::new_with_capacity(41, 1));
        let b = Arc::new(ChannelShared::new_with_capacity(42, 1));
        graph.register(&a);
        graph.register(&b);
        a.try_send(snap_value(&Value::channel_with_shared(b.clone())), false)
            .expect("a queues b");
        b.try_send(snap_value(&Value::channel_with_shared(a.clone())), false)
            .expect("b queues a");
        assert!(a.release_external_ref().reached_zero);
        assert!(b.release_external_ref().reached_zero);

        a.inner.raise_in_flight_claim();
        b.inner.raise_in_flight_claim();
        assert_eq!(a.inner.in_flight_claim_count(), 1);
        assert_eq!(b.inner.in_flight_claim_count(), 1);
        let refused = graph.sweep_unreachable();
        assert_eq!(refused.channels_swept, 0);
        assert_eq!(refused.buffered_dropped, 0);
        assert_eq!(refused.internal_edges_released, 0);
        assert!(!a.is_swept() && !b.is_swept());
        assert_eq!(a.queued_count(), 1);
        assert_eq!(b.queued_count(), 1);
        assert_eq!(graph.registered_count(), 2);

        a.inner.release_in_flight_claim();
        b.inner.release_in_flight_claim();
        let report = graph.sweep_unreachable();
        assert_eq!(report.channels_swept, 2);
        assert_eq!(report.buffered_dropped, 2);
        assert_eq!(report.internal_edges_released, 2);
        assert!(a.is_swept() && b.is_swept());
        assert_eq!(a.internal_ref_count(), 0);
        assert_eq!(b.internal_ref_count(), 0);
        assert_eq!(graph.registered_count(), 0);
    }

    /// Graph-level guarded revalidation: a candidate with a live
    /// waiter entry is refused under the candidate locks even when
    /// its external count reads zero (the entry state is rechecked
    /// directly, isolating the no-waiters condition). Its
    /// unreachable predecessor still sweeps exactly; cancelling
    /// the waiter then lets the candidate sweep.
    #[test]
    fn graph_sweep_refuses_candidate_with_waiter_entry() {
        let graph = ChannelGraph::new();
        let a = Arc::new(ChannelShared::new_with_capacity(51, 1));
        let b = Arc::new(ChannelShared::new_with_capacity(52, 1));
        graph.register(&a);
        graph.register(&b);
        // a queues a snapshot referencing b; b itself is empty.
        a.try_send(snap_value(&Value::channel_with_shared(b.clone())), false)
            .expect("a queues b");
        assert!(a.release_external_ref().reached_zero);
        assert!(b.release_external_ref().reached_zero);

        let waiter = match b.try_receive(false).expect("receive") {
            TryReceive::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        assert_eq!(b.waiting_receiver_count(), 1);
        // Isolate the waiter-entry check: drop the waiter-held
        // external reference directly so the mark phase sees zero
        // while the entry remains registered.
        assert!(b.release_external_ref().reached_zero);
        assert_eq!(b.external_ref_count(), 0);

        let refused = graph.sweep_unreachable();
        assert_eq!(refused.channels_swept, 1, "only the predecessor sweeps");
        assert_eq!(refused.buffered_dropped, 1);
        assert_eq!(refused.internal_edges_released, 1);
        assert!(a.is_swept());
        assert!(!b.is_swept(), "waiter entry must refuse the candidate");
        assert_eq!(b.internal_ref_count(), 0, "predecessor edge released");
        assert_eq!(b.waiting_receiver_count(), 1);

        assert!(matches!(waiter.cancel(), UnregisterOutcome::Removed));
        assert_eq!(b.waiting_receiver_count(), 0);
        let report = graph.sweep_unreachable();
        assert_eq!(report.channels_swept, 1);
        assert_eq!(report.buffered_dropped, 0);
        assert_eq!(report.internal_edges_released, 0);
        assert!(b.is_swept());
        assert_eq!(graph.registered_count(), 0);
    }

    /// Graph-level external-reference refusal: while any cycle
    /// member retains an external reference the whole cycle marks
    /// and nothing sweeps; releasing the last one sweeps it all
    /// with exact counts.
    #[test]
    fn graph_sweep_refuses_externally_referenced_cycle() {
        let graph = ChannelGraph::new();
        let a = Arc::new(ChannelShared::new_with_capacity(61, 1));
        let b = Arc::new(ChannelShared::new_with_capacity(62, 1));
        graph.register(&a);
        graph.register(&b);
        a.try_send(snap_value(&Value::channel_with_shared(b.clone())), false)
            .expect("a queues b");
        b.try_send(snap_value(&Value::channel_with_shared(a.clone())), false)
            .expect("b queues a");
        assert!(a.release_external_ref().reached_zero);
        // b retains its creation external reference.
        let refused = graph.sweep_unreachable();
        assert_eq!(refused.channels_swept, 0);
        assert!(!a.is_swept() && !b.is_swept());
        assert_eq!(a.queued_count(), 1);
        assert_eq!(b.queued_count(), 1);

        assert!(b.release_external_ref().reached_zero);
        let report = graph.sweep_unreachable();
        assert_eq!(report.channels_swept, 2);
        assert_eq!(report.buffered_dropped, 2);
        assert_eq!(report.internal_edges_released, 2);
        assert!(a.is_swept() && b.is_swept());
        assert_eq!(graph.registered_count(), 0);
    }

    /// Regression (issue #242): a candidate source refused under the
    /// candidate locks (here it has a live waiter entry while its
    /// external count was isolated to zero) must also refuse the
    /// candidate it references; its surviving snapshot edge must not
    /// keep that target looking sweepable.
    #[test]
    fn graph_sweep_refused_source_does_not_let_target_sweep() {
        let graph = ChannelGraph::new();
        let source = Arc::new(ChannelShared::new_with_capacity(101, 0));
        let target = Arc::new(ChannelShared::new_with_capacity(102, 1));
        graph.register(&source);
        graph.register(&target);
        assert!(source.release_external_ref().reached_zero);
        assert!(target.release_external_ref().reached_zero);
        let held = Value::list(vec![Value::channel_with_shared(target.clone())]);
        let sender = match source.try_send(snap_value(&held), false).expect("send waits") {
            TrySend::Waiting(token) => token,
            other => panic!("expected Waiting, got {other:?}"),
        };
        assert_eq!(source.waiting_sender_count(), 1);
        assert_eq!(target.internal_ref_count(), 1, "sender snapshot edge");
        // Isolate the waiter-entry refusal: drop the waiter-held
        // external reference so the mark phase sees zero on both
        // channels while the waiter entry remains registered.
        assert!(source.release_external_ref().reached_zero);
        assert_eq!(source.external_ref_count(), 0);
        assert_eq!(target.external_ref_count(), 0);

        let refused = graph.sweep_unreachable();
        assert_eq!(
            refused.channels_swept, 0,
            "live waiter's referenced target must not sweep"
        );
        assert_eq!(refused.buffered_dropped, 0);
        assert_eq!(refused.internal_edges_released, 0);
        assert!(!source.is_swept());
        assert!(!target.is_swept());
        assert_eq!(source.waiting_sender_count(), 1);
        assert_eq!(target.internal_ref_count(), 1);
        assert_eq!(graph.registered_count(), 2);

        assert!(matches!(sender.cancel(), UnregisterOutcome::Removed));
        assert_eq!(source.waiting_sender_count(), 0);
        assert_eq!(
            target.internal_ref_count(),
            0,
            "cancelled sender edge released"
        );
        let report = graph.sweep_unreachable();
        assert_eq!(report.channels_swept, 2);
        assert_eq!(report.internal_edges_released, 0);
        assert!(source.is_swept() && target.is_swept());
        assert_eq!(graph.registered_count(), 0);
    }

    /// Regression (issue #242): an in-flight edge claim raised after
    /// the sweep classified its candidates (the old post-sampling
    /// window) must still refuse the claimed candidate instead of
    /// being missed and swept.
    #[test]
    fn graph_sweep_post_classify_claim_blocks_candidate() {
        let graph = ChannelGraph::new();
        let target = Arc::new(ChannelShared::new_with_capacity(111, 1));
        graph.register(&target);
        assert!(target.release_external_ref().reached_zero);
        let claim_target = target.clone();
        super::graph::set_sweep_post_classify_hook(move || {
            claim_target.inner.raise_in_flight_claim();
        });

        let refused = graph.sweep_unreachable();
        assert_eq!(
            refused.channels_swept, 0,
            "post-classification claim must refuse the candidate"
        );
        assert!(!target.is_swept());
        assert_eq!(target.inner.in_flight_claim_count(), 1);
        assert_eq!(graph.registered_count(), 1);

        // Still refused while the claim remains active.
        assert_eq!(graph.sweep_unreachable().channels_swept, 0);
        assert!(!target.is_swept());

        target.inner.release_in_flight_claim();
        let report = graph.sweep_unreachable();
        assert_eq!(report.channels_swept, 1);
        assert!(target.is_swept());
        assert_eq!(graph.registered_count(), 0);
    }

    /// Regression (issue #242): a claim raised after classification
    /// refuses its source candidate and propagates through surviving
    /// snapshot edges so the referenced target is not swept; any
    /// tentative sweep reservation is aborted, leaving both channels
    /// claimable and sweepable once the claim settles.
    #[test]
    fn graph_sweep_post_classify_claim_refusal_propagates_and_aborts_reservation() {
        let graph = ChannelGraph::new();
        let source = Arc::new(ChannelShared::new_with_capacity(121, 1));
        let target = Arc::new(ChannelShared::new_with_capacity(122, 1));
        graph.register(&source);
        graph.register(&target);
        let held = Value::list(vec![Value::channel_with_shared(target.clone())]);
        assert!(matches!(
            source.try_send(snap_value(&held), false).expect("buffered"),
            TrySend::Committed
        ));
        assert!(source.release_external_ref().reached_zero);
        assert!(target.release_external_ref().reached_zero);
        assert_eq!(target.internal_ref_count(), 1);

        let claim_source = source.clone();
        super::graph::set_sweep_post_classify_hook(move || {
            claim_source.inner.raise_in_flight_claim();
        });
        let refused = graph.sweep_unreachable();
        assert_eq!(refused.channels_swept, 0);
        assert_eq!(refused.buffered_dropped, 0);
        assert_eq!(refused.internal_edges_released, 0);
        assert!(!source.is_swept() && !target.is_swept());
        assert_eq!(source.queued_count(), 1);
        assert_eq!(target.internal_ref_count(), 1);
        assert_eq!(source.inner.in_flight_claim_count(), 1);
        assert_eq!(graph.registered_count(), 2);

        source.inner.release_in_flight_claim();
        let report = graph.sweep_unreachable();
        assert_eq!(report.channels_swept, 2);
        assert_eq!(report.buffered_dropped, 1);
        assert_eq!(report.internal_edges_released, 1);
        assert!(source.is_swept() && target.is_swept());
        assert_eq!(graph.registered_count(), 0);
    }
}

