//! Channel inner state machine: queues, effects, pumping, closing, and
//! clearing under the per-channel lock.

use super::*;

pub(crate) struct ChannelInner {
    pub(crate) capacity: usize,
    pub(crate) state: Mutex<ChannelState>,
    pub(crate) changed: Condvar,
    pub(crate) external_refs: AtomicU64,
    pub(crate) internal_refs: AtomicU64,
    /// Deferred edge adjustments recorded but not yet applied under
    /// this channel's lock (register/release/materialize), plus
    /// registration-entry claims for send snapshots in flight, packed
    /// with two sweep-coordination bits.
    ///
    /// Layout: bits 0..62 hold the in-flight claim count, bit 62
    /// (`SWEEPING_BIT`) is a temporary sweep reservation, and bit 63
    /// (`SWEPT_BIT`) marks a committed sweep. Claims raise and lower
    /// the count lock-free (they can be recorded while holding another
    /// channel lock, including a self-edge on this channel, so they
    /// must not acquire this channel's state lock). A sweep `reserve`
    /// CAS moves the word from exactly zero to `SWEEPING_BIT`: it fails
    /// if any claim is already present, and new claims spin until the
    /// sweep either commits (`SWEPT_BIT`) or aborts (back to zero).
    /// The commit CAS only replaces `SWEEPING_BIT` itself, so a claim
    /// can never be lost between the sweep's decision and its clear.
    /// Claims raised after a committed sweep increment the count while
    /// preserving `SWEPT_BIT`; the channel is closed and never swept
    /// again, but the claim still pairs with its deferred release.
    pub(crate) in_flight_edges: AtomicU64,
}

/// Sweep reservation bit in `ChannelInner::in_flight_edges`.
const SWEEPING_BIT: u64 = 1 << 62;
/// Committed-sweep bit in `ChannelInner::in_flight_edges`.
const SWEPT_BIT: u64 = 1 << 63;
/// Mask for the in-flight claim count stored in `in_flight_edges`.
const IN_FLIGHT_MASK: u64 = SWEEPING_BIT - 1;

impl ChannelInner {
    /// Number of pending in-flight edge claims on this channel.
    #[cfg(test)]
    pub(crate) fn in_flight_claim_count(&self) -> u64 {
        self.in_flight_edges.load(SeqCst) & IN_FLIGHT_MASK
    }

    /// Raise one in-flight edge claim (lock-free; may be called while
    /// holding channel state locks, including this channel's own).
    /// The increment is atomic against sweep reservation: if a sweep
    /// has reserved this channel, wait for it to either commit (then
    /// the target is already swept and the claim pairs with its later
    /// release) or abort (then retry normally).
    pub(crate) fn raise_in_flight_claim(&self) {
        loop {
            let current = self.in_flight_edges.load(SeqCst);
            if current & SWEPT_BIT != 0 {
                // Already swept: no sweep can revisit this channel, so
                // the count only needs to pair with the release.
                self.in_flight_edges.fetch_add(1, SeqCst);
                return;
            }
            if current & SWEEPING_BIT != 0 {
                // The reservation covers only the sweeper's atomic
                // classification/commit transitions (it acquires no
                // further channel locks while the bit is held), so
                // waiting here cannot deadlock with the sweeper even
                // when the caller already holds a channel lock.
                std::thread::yield_now();
                continue;
            }
            if self
                .in_flight_edges
                .compare_exchange_weak(current, current + 1, SeqCst, SeqCst)
                .is_ok()
            {
                return;
            }
        }
    }

    /// Release one in-flight edge claim. Saturating, preserving the
    /// sweep coordination bits.
    pub(crate) fn release_in_flight_claim(&self) {
        loop {
            let current = self.in_flight_edges.load(SeqCst);
            let count = current & IN_FLIGHT_MASK;
            if count == 0 {
                return;
            }
            let next = (current & !IN_FLIGHT_MASK) | (count - 1);
            if self
                .in_flight_edges
                .compare_exchange_weak(current, next, SeqCst, SeqCst)
                .is_ok()
            {
                return;
            }
        }
    }

    /// Try to reserve this channel for a sweep. Succeeds only when no
    /// in-flight claim and no prior sweep state is present. All channel
    /// state locks for the candidate set are already held by the caller.
    pub(crate) fn reserve_for_sweep(&self) -> bool {
        self.in_flight_edges
            .compare_exchange(0, SWEEPING_BIT, SeqCst, SeqCst)
            .is_ok()
    }

    /// Abort an uncommitted sweep reservation, returning the channel to
    /// the normal claimable state.
    pub(crate) fn abort_sweep_reservation(&self) {
        loop {
            let current = self.in_flight_edges.load(SeqCst);
            if current & SWEEPING_BIT == 0 {
                return;
            }
            let next = current & !SWEEPING_BIT;
            if self
                .in_flight_edges
                .compare_exchange_weak(current, next, SeqCst, SeqCst)
                .is_ok()
            {
                return;
            }
        }
    }

    /// Commit a reserved sweep: no claim could be raised while the
    /// reservation was held, so the transition is atomic against any
    /// concurrent claim attempt.
    pub(crate) fn commit_sweep(&self) {
        loop {
            let current = self.in_flight_edges.load(SeqCst);
            if current & SWEPT_BIT != 0 {
                return;
            }
            let next = (current & !SWEEPING_BIT) | SWEPT_BIT;
            if self
                .in_flight_edges
                .compare_exchange_weak(current, next, SeqCst, SeqCst)
                .is_ok()
            {
                return;
            }
        }
    }

    /// Mark the channel swept without requiring a reservation, for the
    /// explicit unconditional teardown path. Preserves any in-flight
    /// claim counts so their paired releases remain exact.
    pub(crate) fn mark_swept_unconditionally(&self) {
        loop {
            let current = self.in_flight_edges.load(SeqCst);
            let next = (current & !SWEEPING_BIT) | SWEPT_BIT;
            if self
                .in_flight_edges
                .compare_exchange_weak(current, next, SeqCst, SeqCst)
                .is_ok()
            {
                return;
            }
        }
    }
}

impl ChannelInner {
    pub(crate) fn new(capacity: usize) -> Self {
        ChannelInner {
            capacity,
            state: Mutex::new(ChannelState::default()),
            changed: Condvar::new(),
            // The creating handle is the first external reference; the
            // runtime releases it when that handle leaves every heap.
            external_refs: AtomicU64::new(1),
            internal_refs: AtomicU64::new(0),
            in_flight_edges: AtomicU64::new(0),
        }
    }
}

#[derive(Default)]
pub(crate) struct ChannelState {
    pub(crate) closed: bool,
    pub(crate) swept: bool,
    pub(crate) queue: VecDeque<TransferSnapshot>,
    pub(crate) senders: VecDeque<SenderEntry>,
    pub(crate) receivers: VecDeque<ReceiverEntry>,
}

pub(crate) struct SenderEntry {
    pub(crate) token: Arc<WaitInner>,
    pub(crate) endpoint_index: usize,
    pub(crate) snapshot: TransferSnapshot,
}

pub(crate) struct ReceiverEntry {
    pub(crate) token: Arc<WaitInner>,
    pub(crate) endpoint_index: usize,
}

/// Side effects accumulated while channel locks are held; executed
/// after every lock is released (snapshot drops outside locks, stale
/// cross-channel cleanup one lock at a time, waker wakeups last).
#[derive(Default)]
pub(crate) struct Effects {
    pub(crate) wakes: Vec<Waker>,
    pub(crate) completed_tokens: Vec<Arc<WaitInner>>,
    pub(crate) dropped_snapshots: Vec<TransferSnapshot>,
    /// Internal-edge adjustments deferred until after the current
    /// channel locks are released. Applying each under its *target*
    /// channel lock (one lock at a time, fixed order) synchronizes
    /// counter changes with the guarded sweep's revalidation under
    /// that same lock; no channel lock is ever taken nested here.
    pub(crate) deferred_edges: Vec<DeferredEdge>,
    /// Channels to pump after every current channel lock is released.
    /// Queued when a Reserved token rolls back to Pending without being
    /// completed: its entries stay registered on every channel it
    /// joined and may be blocked behind a closed or Reserved front, so
    /// each channel is pumped (one lock at a time) by `finish_effects`.
    pub(crate) repump_channels: Vec<Arc<ChannelInner>>,
}

pub(crate) enum DeferredEdge {
    Register(Arc<ChannelShared>),
    Release(Arc<ChannelShared>),
    Materialize(Arc<ChannelShared>),
}

/// Raise in-flight claims for a send snapshot at registration
/// entry — before any channel lock is taken. From this moment a
/// guarded sweep of any target channel observes the pending edge
/// and stands down, covering the whole commit window (verdict,
/// locks, pump), not just the record point. Each claim is settled
/// exactly once: transferred to the deferred Register entry at
/// record time (decremented when that entry applies or is rolled
/// back), or released directly when the snapshot is dropped as a
/// losing/dead endpoint.
pub(crate) fn raise_registration_claims(snapshot: &TransferSnapshot) {
    for target in snapshot.channel_handles() {
        target.inner.raise_in_flight_claim();
    }
}

pub(crate) fn release_registration_claims(snapshot: &TransferSnapshot) {
    for target in snapshot.channel_handles() {
        target.inner.release_in_flight_claim();
    }
}

pub(crate) fn defer_register_edges(effects: &mut Effects, snapshot: &TransferSnapshot) {
    // Transfer the entry claim (see raise_registration_claims): the
    // Register arm decrements it under the target lock when applied
    // (or rollback_deferred settles it). No counter change here.
    for target in snapshot.channel_handles() {
        effects.deferred_edges.push(DeferredEdge::Register(target));
    }
}

pub(crate) fn defer_release_edges(effects: &mut Effects, snapshot: &TransferSnapshot) {
    for target in snapshot.channel_handles() {
        target.inner.raise_in_flight_claim();
        effects.deferred_edges.push(DeferredEdge::Release(target));
    }
}

/// Schedule deferred pumps of every channel the token registered on.
/// Used when a reservation is rolled back to Pending without
/// completion, so entries retained on other channels (e.g. a closed
/// channel's Reserved waiter slot) are reconsidered once the current
/// channel locks are released.
pub(crate) fn defer_repump_channels(effects: &mut Effects, token: &Arc<WaitInner>) {
    effects
        .repump_channels
        .extend(token.channels.iter().cloned());
}

/// Undo deferred edges recorded since `mark` (abandoned-delivery
/// rollback): truncate the queue and settle the in-flight counts
/// raised at record time. Counters themselves were never touched.
pub(crate) fn rollback_deferred(effects: &mut Effects, mark: usize) {
    let removed: Vec<DeferredEdge> = effects.deferred_edges.split_off(mark);
    for edge in removed {
        let target = match edge {
            DeferredEdge::Register(target)
            | DeferredEdge::Release(target)
            | DeferredEdge::Materialize(target) => target,
        };
        target.inner.release_in_flight_claim();
    }
}

/// Record a delivery conversion for a snapshot just popped from a
/// queue/waiting entry. The in-flight count is raised now (under the
/// source lock, lock-free on the target) so a concurrent guarded
/// sweep of the target observes it and stands down; the conversion
/// itself applies later under the target lock.
pub(crate) fn defer_materialize_edges(effects: &mut Effects, snapshot: &TransferSnapshot) {
    for target in snapshot.channel_handles() {
        target.inner.raise_in_flight_claim();
        effects
            .deferred_edges
            .push(DeferredEdge::Materialize(target));
    }
}

pub(crate) fn apply_deferred_edges(edges: Vec<DeferredEdge>) {
    for edge in edges {
        let target = match edge {
            DeferredEdge::Register(target) => {
                let _guard = lock(&target.inner.state);
                atomic_inc(&target.inner.internal_refs);
                target.inner.release_in_flight_claim();
                continue;
            }
            DeferredEdge::Release(target) => {
                let _guard = lock(&target.inner.state);
                atomic_dec(&target.inner.internal_refs);
                target.inner.release_in_flight_claim();
                continue;
            }
            DeferredEdge::Materialize(target) => target,
        };
        let _guard = lock(&target.inner.state);
        atomic_dec(&target.inner.internal_refs);
        atomic_inc(&target.inner.external_refs);
        target.inner.release_in_flight_claim();
    }
}

/// Pump one channel after every caller lock is released, returning the
/// pump's deferred effects for `finish_effects` to drain.
fn pump_channel_effects(inner: &Arc<ChannelInner>) -> Effects {
    let mut effects = Effects::default();
    {
        let mut state = lock(&inner.state);
        pump_locked(inner, inner.capacity, &mut state, &mut effects);
        inner.changed.notify_all();
    }
    effects
}

pub(crate) fn finish_effects(mut effects: Effects) {
    // Deferred edge adjustments first (each under its target lock):
    // counters are coherent before any cleanup pump observes them.
    apply_deferred_edges(std::mem::take(&mut effects.deferred_edges));
    // Drop snapshots outside any channel lock: dropping frees nodes and
    // strong shared handles deterministically.
    let dropped = std::mem::take(&mut effects.dropped_snapshots);
    drop(dropped);
    // Worklist: remove completed tokens' losing entries on other
    // channels (one channel lock at a time, snapshots dropped after
    // releasing it), pumping each cleaned channel so pairs unblocked by
    // the removal still match; and pump every channel of a token whose
    // reservation rolled back to Pending without completion. Tokens
    // completed and channels re-queued by those pumps join the worklist.
    let mut wakes = std::mem::take(&mut effects.wakes);
    let mut pending_tokens: VecDeque<Arc<WaitInner>> = effects.completed_tokens.into();
    let mut pending_pumps: VecDeque<Arc<ChannelInner>> = effects.repump_channels.into();
    let mut seen: HashSet<usize> = HashSet::new();
    loop {
        let mut work_effects = if let Some(token) = pending_tokens.pop_front() {
            if !seen.insert(Arc::as_ptr(&token) as usize) {
                continue;
            }
            cleanup_token_channels(&token)
        } else if let Some(inner) = pending_pumps.pop_front() {
            pump_channel_effects(&inner)
        } else {
            break;
        };
        apply_deferred_edges(std::mem::take(&mut work_effects.deferred_edges));
        let dropped = std::mem::take(&mut work_effects.dropped_snapshots);
        drop(dropped);
        wakes.append(&mut work_effects.wakes);
        pending_tokens.extend(work_effects.completed_tokens);
        pending_pumps.extend(work_effects.repump_channels);
    }
    for waker in wakes {
        waker.wake();
    }
}


pub(crate) fn prune_stale_fronts(inner: &ChannelInner, state: &mut ChannelState, effects: &mut Effects) {
    while state
        .receivers
        .front()
        .map(|entry| entry.token.is_completed())
        .unwrap_or(false)
    {
        let _entry = state.receivers.pop_front().expect("stale receiver checked");
        atomic_dec(&inner.external_refs);
    }
    while state
        .senders
        .front()
        .map(|entry| entry.token.is_completed())
        .unwrap_or(false)
    {
        let entry = state.senders.pop_front().expect("stale sender checked");
        atomic_dec(&inner.external_refs);
        defer_release_edges(effects, &entry.snapshot);
        effects.dropped_snapshots.push(entry.snapshot);
    }
}

/// Complete waiting receivers of a closed channel with `ClosedEmpty`
/// once no buffered message remains. Entries whose token is Reserved
/// (its wait is being completed through another endpoint) or is
/// racing to Completed stay registered: popping a Reserved entry
/// without completing it would lose this channel's closed-empty
/// endpoint if the reservation rolls back, and would drop the
/// external-reference hold still owned by the waiter. Completion
/// cleanup removes completed entries and pumps this channel again.
fn drain_closed_receivers_locked(
    inner: &ChannelInner,
    state: &mut ChannelState,
    effects: &mut Effects,
) {
    if state.receivers.is_empty() {
        return;
    }
    let mut kept: VecDeque<ReceiverEntry> = VecDeque::with_capacity(state.receivers.len());
    while let Some(receiver) = state.receivers.pop_front() {
        let completed = complete_token(
            &receiver.token,
            WaitOutcome::ClosedEmpty {
                endpoint_index: receiver.endpoint_index,
            },
            effects,
        );
        if completed || receiver.token.is_completed() {
            atomic_dec(&inner.external_refs);
        } else {
            kept.push_back(receiver);
        }
    }
    state.receivers = kept;
}

/// Fail waiting senders of a closed channel with `SendClosed` (dropping
/// their snapshots and internal edges), retaining entries whose token
/// is Reserved while its reservation resolves through another endpoint.
/// Popping a Reserved entry without completing it would lose this
/// channel's closed-send outcome if the reservation rolls back to
/// Pending and cleanup/deferred pumps this channel again.
fn drain_closed_senders_locked(
    inner: &ChannelInner,
    state: &mut ChannelState,
    effects: &mut Effects,
) {
    if state.senders.is_empty() {
        return;
    }
    let mut kept: VecDeque<SenderEntry> = VecDeque::with_capacity(state.senders.len());
    while let Some(sender) = state.senders.pop_front() {
        let completed = complete_token(
            &sender.token,
            WaitOutcome::SendClosed {
                endpoint_index: sender.endpoint_index,
            },
            effects,
        );
        if completed || sender.token.is_completed() {
            atomic_dec(&inner.external_refs);
            defer_release_edges(effects, &sender.snapshot);
            effects.dropped_snapshots.push(sender.snapshot);
        } else {
            kept.push_back(sender);
        }
    }
    state.senders = kept;
}

/// Match waiting receivers/senders and promote senders into freed
/// buffer space, FIFO. Caller holds the channel lock. After close,
/// only buffered-to-receiver delivery runs (no sender commits); when
/// the buffer is empty, waiting receivers complete closed-empty, and
/// waiting senders fail closed (Reserved entries stay queued until
/// their reservation resolves and a pump revisits the closed channel).
pub(crate) fn pump_locked(
    inner: &ChannelInner,
    capacity: usize,
    state: &mut ChannelState,
    effects: &mut Effects,
) {
    loop {
        prune_stale_fronts(inner, state, effects);
        // 1. Buffered message -> head receiver (also after close).
        // Reserve before popping anything: if the token was claimed
        // via another channel, the message stays queued untouched.
        if !state.receivers.is_empty() && !state.queue.is_empty() {
            let token = state
                .receivers
                .front()
                .expect("receiver checked")
                .token
                .clone();
            if !token.try_reserve() {
                break;
            }
            let deferred_mark = effects.deferred_edges.len();
            let receiver = state.receivers.pop_front().expect("receiver checked");
            let snapshot = state.queue.pop_front().expect("message checked");
            atomic_dec(&inner.external_refs);
            defer_materialize_edges(effects, &snapshot);
            match store_reserved_outcome(
                &receiver.token,
                WaitOutcome::Received {
                    endpoint_index: receiver.endpoint_index,
                    snapshot,
                },
                effects,
            ) {
                StoreResult::Stored => {}
                StoreResult::Abandoned(outcome) => {
                    // Owner dropped the token mid-delivery: restore
                    // queue/entry positions and waiter hold, undo the
                    // deferred conversion, and complete as Cancelled.
                    // The message stays queued for the next receiver.
                    let snapshot = outcome
                        .into_snapshot()
                        .expect("receiver outcome carries its snapshot");
                    rollback_deferred(effects, deferred_mark);
                    state.queue.push_front(snapshot);
                    state.receivers.push_front(receiver);
                    atomic_inc(&inner.external_refs);
                    // receiver was moved above; re-borrow via front entry
                    let token = state
                        .receivers
                        .front()
                        .expect("restored receiver")
                        .token
                        .clone();
                    token.release_reservation();
                    complete_token(&token, WaitOutcome::Cancelled, effects);
                }
            }
            continue;
        }
        if state.closed {
            // No sender commits after close. Once the buffer is empty,
            // waiting receivers observe closed-empty; while it is not,
            // delivery stopped at a non-pending front receiver (Reserved
            // via another endpoint), so keep every waiter queued for the
            // FIFO drain when that reservation resolves.
            if state.queue.is_empty() {
                drain_closed_receivers_locked(inner, state, effects);
            }
            break;
        }
        // 2. Rendezvous: head sender -> head receiver, never one token
        //    to itself (the other front would be skipped, reordering).
        if capacity == 0 && !state.receivers.is_empty() && !state.senders.is_empty() {
            let same_token = match (state.receivers.front(), state.senders.front()) {
                (Some(r), Some(s)) => Arc::ptr_eq(&r.token, &s.token),
                _ => false,
            };
            if same_token {
                break;
            }
            let receiver_token = state
                .receivers
                .front()
                .expect("receiver checked")
                .token
                .clone();
            let sender_token = state.senders.front().expect("sender checked").token.clone();
            // Claim both endpoints atomically: a partial claim must not
            // roll a receiver reservation back to Pending while a
            // concurrent closer/pruner could observe it.
            if !WaitInner::try_reserve_pair(&receiver_token, &sender_token) {
                break;
            }
            let deferred_mark = effects.deferred_edges.len();
            let receiver = state.receivers.pop_front().expect("receiver checked");
            let sender = state.senders.pop_front().expect("sender checked");
            atomic_dec(&inner.external_refs);
            atomic_dec(&inner.external_refs);
            defer_materialize_edges(effects, &sender.snapshot);
            match store_reserved_outcome(
                &receiver.token,
                WaitOutcome::Received {
                    endpoint_index: receiver.endpoint_index,
                    snapshot: sender.snapshot,
                },
                effects,
            ) {
                StoreResult::Stored => {}
                StoreResult::Abandoned(outcome) => {
                    // Receiver abandoned mid-match: restore both
                    // entries and both waiter holds, undo the deferred
                    // conversion, release both reservations, and
                    // complete the receiver as Cancelled. The sender
                    // stays queued for the next receiver.
                    let snapshot = outcome
                        .into_snapshot()
                        .expect("receiver outcome carries its snapshot");
                    rollback_deferred(effects, deferred_mark);
                    state.senders.push_front(SenderEntry {
                        token: sender.token.clone(),
                        endpoint_index: sender.endpoint_index,
                        snapshot,
                    });
                    state.receivers.push_front(receiver);
                    atomic_inc(&inner.external_refs);
                    atomic_inc(&inner.external_refs);
                    let receiver_token = state
                        .receivers
                        .front()
                        .expect("restored receiver")
                        .token
                        .clone();
                    let sender_token = state
                        .senders
                        .front()
                        .expect("restored sender")
                        .token
                        .clone();
                    receiver_token.release_reservation();
                    complete_token(&receiver_token, WaitOutcome::Cancelled, effects);
                    if sender_token.is_abandoned() {
                        // Sender was abandoned too: releasing its
                        // reservation would return it to Pending with
                        // no completer (zombie). It is still Reserved
                        // here, so store Cancelled directly.
                        let _ =
                            store_reserved_outcome(&sender_token, WaitOutcome::Cancelled, effects);
                    } else {
                        // Non-completing rollback: the sender token
                        // returns to Pending with its entries intact,
                        // including ones retained on closed channels.
                        // Schedule deferred pumps of every channel it
                        // joined so those entries are revisited once
                        // this channel's lock is released.
                        sender_token.release_reservation();
                        defer_repump_channels(effects, &sender_token);
                    }
                    continue;
                }
            }
            // Sender abandoned at store time: its snapshot was already
            // delivered to the receiver above, which stands; the
            // sender token completes as Cancelled instead of Sent.
            // The token is still Reserved here, so store Cancelled
            // directly — complete_token's try_reserve would fail.
            match store_reserved_outcome(
                &sender.token,
                WaitOutcome::Sent {
                    endpoint_index: sender.endpoint_index,
                },
                effects,
            ) {
                StoreResult::Stored => {}
                StoreResult::Abandoned(_) => {
                    let _ = store_reserved_outcome(&sender.token, WaitOutcome::Cancelled, effects);
                }
            }
            continue;
        }
        // 3. Buffer space -> promote head sender into the queue.
        if state.queue.len() < capacity && !state.senders.is_empty() {
            let same_token_own_receive = state.queue.is_empty()
                && match (state.receivers.front(), state.senders.front()) {
                    (Some(r), Some(s)) => Arc::ptr_eq(&r.token, &s.token),
                    _ => false,
                };
            if same_token_own_receive {
                break;
            }
            let sender_token = state.senders.front().expect("sender checked").token.clone();
            if !sender_token.try_reserve() {
                break;
            }
            let sender = state.senders.pop_front().expect("sender checked");
            atomic_dec(&inner.external_refs);
            // Internal edges were registered when the sender waited;
            // the snapshot now waits in the buffer instead.
            state.queue.push_back(sender.snapshot);
            match store_reserved_outcome(
                &sender.token,
                WaitOutcome::Sent {
                    endpoint_index: sender.endpoint_index,
                },
                effects,
            ) {
                StoreResult::Stored => {}
                StoreResult::Abandoned(_) => {
                    // Sender abandoned at store time: withdraw the
                    // just-promoted snapshot from the queue tail
                    // (dropping it and releasing its edges) and
                    // complete the sender as Cancelled.
                    let snapshot = state
                        .queue
                        .pop_back()
                        .expect("just-promoted snapshot is at the tail");
                    defer_release_edges(effects, &snapshot);
                    effects.dropped_snapshots.push(snapshot);
                    // Token is still Reserved: store Cancelled
                    // directly (complete_token would fail to reserve).
                    let _ = store_reserved_outcome(&sender.token, WaitOutcome::Cancelled, effects);
                }
            }
            continue;
        }
        break;
    }
    if state.closed {
        drain_closed_senders_locked(inner, state, effects);
    }
}

pub(crate) fn close_locked(
    inner: &ChannelInner,
    capacity: usize,
    state: &mut ChannelState,
    effects: &mut Effects,
) -> bool {
    if state.closed {
        return false;
    }
    state.closed = true;
    // Drain buffered messages FIFO into waiting receivers first, then
    // complete receivers that still wait with closed-empty and fail
    // waiting senders with SendClosed (pump_locked). If a Reserved
    // front stops the pump with messages still buffered, receivers and
    // senders whose tokens are Reserved stay queued so buffered
    // messages are delivered FIFO and closed outcomes are delivered
    // once that reservation resolves (cleanup/deferred pumps revisit
    // this closed channel).
    pump_locked(inner, capacity, state, effects);
    true
}

pub(crate) fn clear_locked(
    inner: &ChannelInner,
    state: &mut ChannelState,
    effects: &mut Effects,
) -> ChannelSweepReport {
    let mut report = ChannelSweepReport::default();
    state.closed = true;
    state.swept = true;
    while let Some(snapshot) = state.queue.pop_front() {
        report.internal_edges_released += snapshot.channel_handles().len();
        defer_release_edges(effects, &snapshot);
        effects.dropped_snapshots.push(snapshot);
        report.buffered_dropped += 1;
    }
    while let Some(sender) = state.senders.pop_front() {
        atomic_dec(&inner.external_refs);
        report.internal_edges_released += sender.snapshot.channel_handles().len();
        defer_release_edges(effects, &sender.snapshot);
        effects.dropped_snapshots.push(sender.snapshot);
        report.waiting_senders_dropped += 1;
        complete_token(
            &sender.token,
            WaitOutcome::SendClosed {
                endpoint_index: sender.endpoint_index,
            },
            effects,
        );
    }
    while let Some(receiver) = state.receivers.pop_front() {
        atomic_dec(&inner.external_refs);
        report.waiting_receivers_dropped += 1;
        complete_token(
            &receiver.token,
            WaitOutcome::ClosedEmpty {
                endpoint_index: receiver.endpoint_index,
            },
            effects,
        );
    }
    report
}

