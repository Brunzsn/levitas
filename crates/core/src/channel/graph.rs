//! Channel graph bookkeeping, snapshots, sweeps, and internal-edge
//! registration helpers.

use super::*;

/// Result of `release_external_ref`: the count after release and
/// whether it reached zero (the runtime's collection safepoint signal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExternalRefRelease {
    pub remaining: u64,
    pub reached_zero: bool,
}

/// Point snapshot of one channel's graph-relevant state for the
/// collector: lock taken once, targets copied out.
#[derive(Debug, Clone)]
pub struct ChannelGraphSnapshot {
    pub external_refs: u64,
    pub internal_refs: u64,
    pub capacity: usize,
    pub closed: bool,
    pub swept: bool,
    pub queued: usize,
    pub waiting_senders: usize,
    pub waiting_receivers: usize,
    /// Distinct internal-edge targets (queued then waiting snapshots),
    /// deduplicated by allocation identity, first-encountered order.
    pub internal_targets: Vec<Arc<ChannelShared>>,
}

/// What one channel `sweep` dropped.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ChannelSweepReport {
    pub buffered_dropped: usize,
    pub waiting_senders_dropped: usize,
    pub waiting_receivers_dropped: usize,
    /// Distinct (snapshot, target) internal edges released.
    pub internal_edges_released: usize,
}

/// What one `ChannelGraph` sweep dropped, aggregated over channels.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ChannelGraphSweepReport {
    pub channels_swept: usize,
    pub buffered_dropped: usize,
    pub waiting_senders_dropped: usize,
    pub waiting_receivers_dropped: usize,
    /// Distinct (snapshot, target) internal edges released.
    pub internal_edges_released: usize,
}

/// Add one internal edge per distinct channel handle in `snapshot`
/// (its `channel_handles()`), as when a snapshot is enqueued in a
/// channel queue or a waiting sender entry. Each adjustment is made
/// under the target channel's lock; callers must not hold any channel
/// lock (internal engine paths defer instead — see `Effects`).
pub fn register_snapshot_internal_edges(snapshot: &TransferSnapshot) {
    for target in snapshot.channel_handles() {
        let _guard = lock(&target.inner.state);
        atomic_inc(&target.inner.internal_refs);
    }
}

/// Release the internal edges `register_snapshot_internal_edges`
/// added for `snapshot`, as when it is dropped without delivery
/// (cancelled/closed/swept/losing entries). Saturating: releasing
/// more often than registering never underflows.
pub fn release_snapshot_internal_edges(snapshot: &TransferSnapshot) {
    for target in snapshot.channel_handles() {
        let _guard = lock(&target.inner.state);
        atomic_dec(&target.inner.internal_refs);
    }
}

/// Convert `snapshot`'s internal edges to external references, as
/// when a queued/waiting snapshot is delivered to a receiver for
/// materialization into the destination heap (SPEC 10.7).
///
/// Precondition: each distinct channel in the snapshot currently
/// carries this snapshot's internal edge — i.e. the snapshot was
/// registered with `register_snapshot_internal_edges`, enqueued in
/// a channel queue/waiting entry, or is being delivered through
/// the core operations (which perform the conversion themselves;
/// do not convert twice). Converting an unregistered snapshot
/// would decrement another snapshot's edge (the counter is
/// saturating and cannot tell edges apart); callers materializing
/// a never-enqueued snapshot (isolate spawn) should instead charge
/// the destination handle directly with `add_external_ref` (the
/// executor's `adopt_channel_value` hook does exactly this).
/// Callers must not hold any channel lock.
pub fn materialize_snapshot_internal_edges(snapshot: &TransferSnapshot) {
    for target in snapshot.channel_handles() {
        // Both counters move inside the target lock, atomically with
        // respect to the guarded sweep's revalidation under it.
        let _guard = lock(&target.inner.state);
        atomic_dec(&target.inner.internal_refs);
        atomic_inc(&target.inner.external_refs);
    }
}

/// Registry of live channels for mark/sweep collection (SPEC 10.7).
/// A runtime registers each channel on creation/materialization —
/// every channel that can participate in a cross-isolate cycle
/// (including unregistered intermediates reached through queued
/// snapshots, which are traversed during marking) must be
/// registered, because only registered channels are swept;
/// `sweep_unreachable` marks from channels with a positive external
/// reference count, following internal edges through queued/waiting
/// snapshots, then sweeps unmarked registered channels (dropping
/// their snapshots and releasing internal edges, cascading through
/// cycles) and unregisters them. The registry lock is never held
/// while a channel lock is taken.
#[derive(Default)]
pub struct ChannelGraph {
    pub(crate) channels: Mutex<HashMap<usize, Weak<ChannelShared>>>,
}

impl ChannelGraph {
    pub fn new() -> Self {
        ChannelGraph::default()
    }

    pub(crate) fn key(shared: &Arc<ChannelShared>) -> usize {
        Arc::as_ptr(shared) as usize
    }

    pub fn register(&self, shared: &Arc<ChannelShared>) -> bool {
        let mut channels = lock(&self.channels);
        // A stale entry whose allocation already dropped (and whose
        // address may since have been reused) does not count as a
        // live registration of this channel.
        let inserted = match channels.get(&Self::key(shared)) {
            Some(weak) => weak.upgrade().is_none(),
            None => true,
        };
        channels.insert(Self::key(shared), Arc::downgrade(shared));
        inserted
    }

    pub fn unregister(&self, shared: &Arc<ChannelShared>) {
        lock(&self.channels).remove(&Self::key(shared));
    }

    /// Strong handles to registered channels still strongly held
    /// anywhere; dead weak entries are pruned.
    pub fn live_channels(&self) -> Vec<Arc<ChannelShared>> {
        let mut channels = lock(&self.channels);
        let mut out = Vec::with_capacity(channels.len());
        // One upgrade per entry: collect live strong handles and
        // prune dead weak entries in the same pass.
        channels.retain(|_, weak| match weak.upgrade() {
            Some(shared) => {
                out.push(shared);
                true
            }
            None => false,
        });
        out
    }

    pub fn registered_count(&self) -> usize {
        self.live_channels().len()
    }

    /// Mark phase over an already-collected live-channel list:
    /// allocation keys of every channel reachable from a channel
    /// with a positive external reference count, following
    /// internal edges. Unregistered targets reached by an edge are
    /// included and traversed (their own edges are read directly).
    /// Each visited channel's snapshots are enumerated once.
    pub(crate) fn mark_reachable_from(live: &[Arc<ChannelShared>]) -> HashSet<usize> {
        let mut visited: HashSet<usize> = HashSet::with_capacity(live.len());
        let mut pending: VecDeque<Arc<ChannelShared>> = VecDeque::new();
        for channel in live {
            if channel.external_ref_count() > 0 && visited.insert(Self::key(channel)) {
                pending.push_back(channel.clone());
            }
        }
        while let Some(channel) = pending.pop_front() {
            for target in channel.internal_channel_handles() {
                if visited.insert(Self::key(&target)) {
                    pending.push_back(target);
                }
            }
        }
        visited
    }

    /// Mark phase: allocation keys of every channel reachable from a
    /// channel with a positive external reference count, following
    /// internal edges. Unregistered targets reached by an edge are
    /// included and traversed (their own edges are read directly).
    pub fn mark_reachable(&self) -> HashSet<usize> {
        Self::mark_reachable_from(&self.live_channels())
    }

    pub fn is_reachable(&self, shared: &Arc<ChannelShared>) -> bool {
        self.mark_reachable().contains(&Self::key(shared))
    }

    /// Sweep phase: clear every registered channel the mark phase did
    /// not reach, cascading internal-edge releases, and unregister
    /// them. Channels with live waiters are never swept: a waiting
    /// entry holds an external reference, so such channels mark.
    ///
    /// One mark over one live-channel list, then one locked epoch:
    /// all candidates are locked simultaneously (fixed inner-address
    /// order, the same order multi-endpoint registration uses).
    /// Candidate-to-candidate edges are enumerated once over every
    /// candidate queued and waiting snapshot (distinct handles per
    /// snapshot, looked up in O(1) by allocation identity), recording
    /// each source's outgoing targets for fixed-point refusal and
    /// cascade accounting.
    ///
    /// A candidate is sweepable only if it is not already swept, has
    /// no external references, no waiters, no in-flight edge claims,
    /// and its internal-reference count equals the number of internal
    /// edges from the *sweepable* sources alone. The sweepable set is
    /// therefore computed as the greatest fixed point: a source that
    /// is refused (became externally referenced, has waiters, has an
    /// in-flight claim, or itself failed the count check) keeps its
    /// outgoing snapshots alive, so its targets cannot be swept
    /// either; their incoming count no longer matches the edges from
    /// remaining sweepable sources and they are refused in turn.
    ///
    /// The still-sweepable candidates are then atomically reserved
    /// for sweeping through `ChannelInner::reserve_for_sweep`, which
    /// only succeeds from an exactly-zero edge-state word. A
    /// concurrent lock-free claim (registration entry, deferred
    /// materialize/release) either lands before the reservation and
    /// makes the CAS fail, refusing that candidate and propagating to
    /// its targets, or observes the reservation and waits for the
    /// commit/abort decision. Reservations on candidates that fail
    /// (or are refused by a failed predecessor) are aborted, so every
    /// candidate is either cleared while reserved-and-committed or
    /// left fully claimable; no claim can be lost between the check
    /// and the clear. After all surviving candidates transition to
    /// the committed swept marker, their state is cleared under the
    /// same still-held locks. Deferred edge releases, snapshot drops,
    /// and unregistering run after all candidate locks are released,
    /// in the original clear order.
    pub fn sweep_unreachable(&self) -> ChannelGraphSweepReport {
        let mut report = ChannelGraphSweepReport::default();
        let live = self.live_channels();
        let reachable = Self::mark_reachable_from(&live);
        let mut candidates: Vec<Arc<ChannelShared>> = live
            .into_iter()
            .filter(|channel| !reachable.contains(&Self::key(channel)))
            .collect();
        if candidates.is_empty() {
            return report;
        }
        candidates.sort_by_key(|channel| Arc::as_ptr(&channel.inner) as usize);
        let candidate_count = candidates.len();
        let candidate_index_by_key: HashMap<usize, usize> = candidates
            .iter()
            .enumerate()
            .map(|(index, channel)| (Self::key(channel), index))
            .collect();
        let swept: Vec<Arc<ChannelShared>> = {
            let mut guards: Vec<MutexGuard<'_, ChannelState>> = candidates
                .iter()
                .map(|channel| lock(&channel.inner.state))
                .collect();
            // One pass over all candidate snapshots: count distinct
            // candidate-to-candidate edges per target and record
            // each source candidate's outgoing target indexes (one
            // entry per (snapshot, target) incidence).
            let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); candidate_count];
            for (source, state) in guards.iter().enumerate() {
                let snapshots = state
                    .queue
                    .iter()
                    .chain(state.senders.iter().map(|sender| &sender.snapshot));
                for snapshot in snapshots {
                    for target in snapshot.channel_handle_refs() {
                        if let Some(&target_index) =
                            candidate_index_by_key.get(&(Arc::as_ptr(target) as usize))
                        {
                            outgoing[source].push(target_index);
                        }
                    }
                }
            }
            // Counter snapshot for this locked epoch. External,
            // internal, waiter, and swept state can only change
            // under these locks (all held); lock-free in-flight
            // claims are synchronized through the reservation CAS
            // below (and rechecked there).
            let internal_refs: Vec<i64> = candidates
                .iter()
                .map(|channel| channel.inner.internal_refs.load(SeqCst) as i64)
                .collect();
            // Base eligibility: a source that fails any of these
            // conditions cannot be swept, so its outgoing snapshots
            // survive and it contributes no edges to its targets.
            let mut active: Vec<bool> = (0..candidate_count)
                .map(|index| {
                    !guards[index].swept
                        && candidates[index].inner.external_refs.load(SeqCst) == 0
                        && candidates[index].inner.in_flight_edges.load(SeqCst) == 0
                        && guards[index].senders.is_empty()
                        && guards[index].receivers.is_empty()
                })
                .collect();
            // Greatest fixed point: count expected incoming edges from
            // active sources, then remove any active candidate whose
            // actual internal count differs from that prediction
            // (outside edge, refused source's surviving edge, or a
            // removed sweepable source). Removing a source subtracts
            // its outgoing edges from its targets' expected counts and
            // can refuse those targets in turn.
            let mut expected: Vec<i64> = vec![0; candidate_count];
            for source in 0..candidate_count {
                if active[source] {
                    for &target in &outgoing[source] {
                        expected[target] += 1;
                    }
                }
            }
            let mut refused_worklist: VecDeque<usize> = VecDeque::new();
            for index in 0..candidate_count {
                if active[index] && internal_refs[index] != expected[index] {
                    active[index] = false;
                    refused_worklist.push_back(index);
                }
            }
            while let Some(source) = refused_worklist.pop_front() {
                for &target in &outgoing[source] {
                    expected[target] -= 1;
                    if active[target] && internal_refs[target] != expected[target] {
                        active[target] = false;
                        refused_worklist.push_back(target);
                    }
                }
            }
            // Test-only hook at the point where the old sweep had
            // finished sampling counters and was about to clear:
            // raising a claim here must still prevent the sweep.
            #[cfg(test)]
            run_sweep_post_classify_hook();
            // Atomically reserve the active candidates for sweeping.
            // A failed reservation (a concurrent claim landed after
            // classification) refuses that candidate and everything
            // forward-reachable from it, because its surviving
            // snapshots keep those targets referenced; unfreeze any
            // descendant already reserved. Already-reserved sources
            // that point at a newly refused target remain sweepable:
            // clearing them drops their edge to the refused target.
            let mut in_sweep = active;
            let mut reserved: Vec<bool> = vec![false; candidate_count];
            let remove_forward =
                |start: usize, in_sweep: &mut [bool], reserved: &mut [bool]| {
                    let mut stack = vec![start];
                    while let Some(index) = stack.pop() {
                        if !in_sweep[index] {
                            continue;
                        }
                        in_sweep[index] = false;
                        if reserved[index] {
                            reserved[index] = false;
                            candidates[index].inner.abort_sweep_reservation();
                        }
                        for &target in &outgoing[index] {
                            if in_sweep[target] {
                                stack.push(target);
                            }
                        }
                    }
                };
            for index in 0..candidate_count {
                if !in_sweep[index] || reserved[index] {
                    continue;
                }
                if candidates[index].inner.reserve_for_sweep() {
                    reserved[index] = true;
                } else {
                    remove_forward(index, &mut in_sweep, &mut reserved);
                }
            }
            // Every remaining candidate holds its reservation (no
            // claim can be raised while reserved), so committing all
            // of them cannot fail. Commit before clearing so clear-time
            // deferred releases targeting another swept candidate see
            // the committed marker instead of an aborted reservation.
            let sweep_indexes: Vec<usize> = (0..candidate_count)
                .filter(|&index| in_sweep[index])
                .collect();
            for &index in &sweep_indexes {
                debug_assert!(reserved[index]);
                candidates[index].inner.commit_sweep();
            }
            let mut effects = Effects::default();
            let mut swept_arcs: Vec<Arc<ChannelShared>> = Vec::new();
            for &index in &sweep_indexes {
                let swept_one =
                    clear_locked(&candidates[index].inner, &mut guards[index], &mut effects);
                report.channels_swept += 1;
                report.buffered_dropped += swept_one.buffered_dropped;
                report.waiting_senders_dropped += swept_one.waiting_senders_dropped;
                report.waiting_receivers_dropped += swept_one.waiting_receivers_dropped;
                report.internal_edges_released += swept_one.internal_edges_released;
                candidates[index].inner.changed.notify_all();
                swept_arcs.push(candidates[index].clone());
            }
            if swept_arcs.is_empty() {
                Vec::new()
            } else {
                drop(guards);
                finish_effects(effects);
                swept_arcs
            }
        };
        for channel in &swept {
            self.unregister(channel);
        }
        report
    }
}

#[cfg(test)]
thread_local! {
    static SWEEP_POST_CLASSIFY_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// Install a one-shot hook invoked by `sweep_unreachable` on the
/// current thread after candidate classification and before sweep
/// reservations (test-only deterministic race cover).
#[cfg(test)]
pub(super) fn set_sweep_post_classify_hook(hook: impl FnOnce() + 'static) {
    SWEEP_POST_CLASSIFY_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(hook));
    });
}

#[cfg(test)]
fn run_sweep_post_classify_hook() {
    let hook = SWEEP_POST_CLASSIFY_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}
