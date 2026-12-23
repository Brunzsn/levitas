//! Lazy timer host async driver implementation.

use super::*;

/// Lock a timer mutex, recovering the guarded value if it was poisoned,
/// matching the channel lock policy.
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Std-only lazy timer driver (SPEC 10.5 std.time.sleep, 13.3): a
/// HostAsyncDriver whose single background thread is created only on
/// the first schedule_wake call -- constructing the driver, or running
/// synchronous scripts, never starts a thread. The thread sleeps on a
/// condvar until the nearest deadline (or a new earlier entry /
/// shutdown), then wakes every due waker. Dropping the driver signals
/// shutdown, wakes the thread, and joins it.
pub struct LazyTimerDriver {
    state: Arc<LazyTimerState>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>
}

struct LazyTimerState {
    inner: std::sync::Mutex<LazyTimerInner>,
    cvar: std::sync::Condvar,
}

struct LazyTimerInner {
    entries: Vec<(std::time::Instant, u64, HostWaker)>,
    next_seq: u64,
    shutdown: bool,
    thread_started: bool,
}

impl LazyTimerDriver {
    pub fn new() -> Self {
        LazyTimerDriver {
            state: Arc::new(LazyTimerState {
                inner: std::sync::Mutex::new(LazyTimerInner {
                    entries: Vec::new(),
                    next_seq: 0,
                    shutdown: false,
                    thread_started: false,
                }),
                cvar: std::sync::Condvar::new(),
            }),
            thread: std::sync::Mutex::new(None),
        }
    }

    pub fn thread_started(&self) -> bool {
        lock(&self.state.inner).thread_started
    }

    pub fn pending_wakes(&self) -> usize {
        lock(&self.state.inner).entries.len()
    }

    fn ensure_thread(&self) {
        let needs_spawn = {
            let mut inner = lock(&self.state.inner);
            if inner.thread_started || inner.shutdown { false } else { inner.thread_started = true; true }
        };
        if needs_spawn {
            let state = self.state.clone();
            let handle = std::thread::spawn(move || lazy_timer_loop(state));
            *lock(&self.thread) = Some(handle);
        }
    }
}

impl Default for LazyTimerDriver {
    fn default() -> Self { Self::new() }
}

impl HostAsyncDriver for LazyTimerDriver {
    fn name(&self) -> &str { "lazy std timer driver" }

    fn register_waker(&self, _waker: &HostWaker) -> Result<(), HostError> {
        Err(HostError::host("host async driver does not register wakers"))
    }

    fn schedule_wake(&self, delay: Duration, waker: HostWaker) -> Result<(), HostError> {
        {
            let mut inner = lock(&self.state.inner);
            if inner.shutdown {
                return Err(HostError::host("timer driver has been shut down"));
            }
            let deadline = match std::time::Instant::now().checked_add(delay) {
                Some(deadline) => deadline,
                None => return Err(HostError::value("wakeup delay is too large")),
            };
            let seq = inner.next_seq;
            inner.next_seq += 1;
            inner.entries.push((deadline, seq, waker));
        }
        self.ensure_thread();
        self.state.cvar.notify_all();
        Ok(())
    }

    fn unregister_waker(&self, waker: &HostWaker) {
        let mut inner = lock(&self.state.inner);
        inner.entries.retain(|(_, _, w)| !w.same_handler(waker));
    }
}

impl Drop for LazyTimerDriver {
    fn drop(&mut self) {
        {
            let mut inner = lock(&self.state.inner);
            inner.shutdown = true;
            inner.entries.clear();
        }
        self.state.cvar.notify_all();
        if let Some(handle) = lock(&self.thread).take() {
            let _ = handle.join();
        }
    }
}

fn lazy_timer_loop(state: Arc<LazyTimerState>) {
    let mut due: Vec<(std::time::Instant, u64, HostWaker)> = Vec::new();
    let mut pending: Vec<(std::time::Instant, u64, HostWaker)> = Vec::new();
    loop {
        {
            let mut inner = lock(&state.inner);
            loop {
                if inner.shutdown { return; }
                let now = std::time::Instant::now();
                due.clear();
                pending.clear();
                for entry in inner.entries.drain(..) {
                    if entry.0 <= now { due.push(entry); } else { pending.push(entry); }
                }
                std::mem::swap(&mut inner.entries, &mut pending);
                if !due.is_empty() {
                    due.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                    break;
                }
                match inner.entries.iter().map(|(d, _, _)| *d).min() {
                    Some(deadline) => {
                        let wait = deadline.saturating_duration_since(now);
                        let (guard, _) = state.cvar.wait_timeout(inner, wait)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        inner = guard;
                    }
                    None => {
                        inner = state.cvar.wait(inner)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                }
            }
        }
        for (_, _, waker) in due.drain(..) {
            waker.wake();
        }
    }
}
