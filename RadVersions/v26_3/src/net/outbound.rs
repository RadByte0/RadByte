//! Bounded per-player outbound packet queue plus a process-global byte budget.
//!
//! Accounting model:
//! - Per-player queued bytes are reserved before enqueue and released on dequeue
//!   or rollback after a failed/cancelled send (the original behaviour).
//! - When a [`GlobalOutboundBudget`] applies, every queued frame additionally
//!   owns a [`GlobalOutboundPermit`]. Dropping the frame -- dequeue in
//!   [`OutboundReceiver::recv`], receiver shutdown with frames still buffered,
//!   or a failed/cancelled send -- releases the global bytes exactly once.
//!   There is no manual release on the frame path, so accounting cannot leak
//!   or double-count when a session ends with a non-empty queue.
//!
//! Backpressure / failure semantics (channel level):
//! - [`OutboundSender::try_send`] exceeding either budget rejects the frame and
//!   disconnects the session (the existing per-player overflow semantics,
//!   extended to the global budget) -- with one fairness exception: a frame
//!   that keeps the sender at or under its guaranteed fair-floor share of the
//!   global budget is admitted even when the global budget is full, so one
//!   slow client's queue cannot starve every other player (see
//!   [`GlobalOutboundBudget::fair_floor_bytes`]).
//! - [`OutboundSender::send_wait`] waits, cancellably, for both budgets (with
//!   the same fair-floor admission); it never holds a reservation while
//!   waiting. A single frame larger than either budget can never fit, so it
//!   disconnects and returns `false`.
//! - [`OutboundSender::try_send_droppable`] is the droppable packet class
//!   (e.g. chunk-streaming batches that can be re-sent later): exceeding
//!   either budget drops the frame silently -- counted and logged rarely --
//!   and never disconnects the session. Droppable frames do not use the
//!   fair-floor guarantee; that reserve is for important traffic only.

use super::*;

/// Maximum queued outbound bytes per player before disconnecting.
pub const MAX_PLAYER_OUTBOUND_BYTES: usize = 64 * 1024 * 1024;

/// Default process-global queued outbound byte budget (256 MiB).
///
/// Rationale: the per-player cap is 64 MiB, so 100 players could otherwise
/// queue ~6.25 GiB in the worst case. 256 MiB lets one slow player use a
/// full per-player burst (64 MiB) alongside several others, and lets the
/// default 20-player server run at ~12 MiB queued per player, while still
/// bounding total queued memory regardless of player count. Healthy clients
/// drain the writer promptly, so this is a backstop against slow/stuck
/// clients rather than a limit hit in normal LAN play.
pub const DEFAULT_GLOBAL_OUTBOUND_BYTES: usize = 256 * 1024 * 1024;

/// Divisor for the per-player guaranteed fair-floor share of a global budget:
/// a budget's floor is `max_bytes / GLOBAL_FAIR_FLOOR_DIVISOR` (16 MiB for
/// the default 256 MiB budget). Rationale: at the default 20-player scale
/// this guarantees every player ample queued space for important packets
/// (entity spawns, teleports, chat) even while a few slow clients saturate
/// the global budget, while still bounding the over-admission a full set of
/// players can force to roughly one extra floor per active player.
pub const GLOBAL_FAIR_FLOOR_DIVISOR: usize = 16;

/// Token bucket with burst capacity and steady refill, for per-player
/// chat/command/suggestion rate limits in the play loop.
///
/// Starts full. [`TokenBucket::try_take_at`] refills by elapsed time (from
/// the caller-supplied monotonic instant, so tests are deterministic), then
/// deducts `cost` tokens iff affordable; denied attempts deduct nothing and
/// only bump the [`TokenBucket::denied`] counter used for rare logging.
#[derive(Debug)]
pub struct TokenBucket {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last_refill: std::time::Instant,
    denied: u64,
}

impl TokenBucket {
    /// Creates a full bucket allowing bursts of `capacity` tokens and a
    /// steady refill of `refill_per_sec` tokens per second.
    pub fn new(capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            tokens: capacity,
            capacity,
            refill_per_sec,
            last_refill: std::time::Instant::now(),
            denied: 0,
        }
    }

    fn refill(&mut self, now: std::time::Instant) {
        let elapsed = now.saturating_duration_since(self.last_refill);
        if !elapsed.is_zero() {
            self.tokens =
                (self.tokens + elapsed.as_secs_f64() * self.refill_per_sec).min(self.capacity);
            self.last_refill = now;
        }
    }

    /// Deducts `cost` tokens at instant `now` if affordable.
    pub fn try_take_at(&mut self, cost: f64, now: std::time::Instant) -> bool {
        self.refill(now);
        if self.tokens >= cost {
            self.tokens -= cost;
            true
        } else {
            self.denied = self.denied.saturating_add(1);
            false
        }
    }

    /// Deducts one token at the current instant if affordable.
    pub fn try_take(&mut self) -> bool {
        self.try_take_at(1.0, std::time::Instant::now())
    }

    /// Tokens currently available at instant `now` (after refill accounting,
    /// without deducting).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn available_at(&mut self, now: std::time::Instant) -> f64 {
        self.refill(now);
        self.tokens
    }

    /// Total denied `try_take*` attempts since creation.
    pub fn denied(&self) -> u64 {
        self.denied
    }
}

struct GlobalBudgetInner {
    used_bytes: AtomicUsize,
    max_bytes: usize,
    fair_floor_bytes: usize,
    space_available: Arc<tokio::sync::Notify>,
}

impl std::fmt::Debug for GlobalBudgetInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlobalBudgetInner")
            .field("used_bytes", &self.used_bytes.load(Ordering::Relaxed))
            .field("max_bytes", &self.max_bytes)
            .field("fair_floor_bytes", &self.fair_floor_bytes)
            .finish_non_exhaustive()
    }
}

impl GlobalBudgetInner {
    fn try_acquire(self: &Arc<Self>, len: usize) -> Option<GlobalOutboundPermit> {
        // `try_update` retries under contention, so an `Err` here really
        // means "does not fit", never a spurious CAS failure.
        self.used_bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(len)
                    .filter(|&total| total <= self.max_bytes)
            })
            .ok()?;
        Some(GlobalOutboundPermit {
            budget: Arc::clone(self),
            len,
        })
    }

    /// Fair-floor acquisition: admits `len` bytes when they fit the global
    /// budget as usual, or when the sender's total queued bytes after this
    /// frame (`player_total_bytes`, a snapshot the caller took while holding
    /// its per-player reservation) stay within the guaranteed fair floor.
    /// The floor path may push `used_bytes` past `max_bytes` by design --
    /// that overshoot is the guarantee being honoured.
    fn try_acquire_fair(
        self: &Arc<Self>,
        len: usize,
        player_total_bytes: usize,
    ) -> Option<GlobalOutboundPermit> {
        let within_floor = player_total_bytes <= self.fair_floor_bytes;
        self.used_bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(len)
                    .filter(|&total| total <= self.max_bytes || within_floor)
            })
            .ok()?;
        Some(GlobalOutboundPermit {
            budget: Arc::clone(self),
            len,
        })
    }

    fn release(&self, len: usize) {
        if len == 0 {
            return;
        }
        let _ = self
            .used_bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                Some(used.saturating_sub(len))
            });
        self.space_available.notify_waiters();
    }
}

/// RAII reservation of `len` bytes against a [`GlobalOutboundBudget`].
///
/// Released exactly once, on drop or on [`GlobalOutboundPermit::release`].
/// Queued outbound frames hold one of these, which is what makes global
/// accounting leak-proof on drain/drop/error paths.
#[derive(Debug)]
pub struct GlobalOutboundPermit {
    budget: Arc<GlobalBudgetInner>,
    len: usize,
}

impl GlobalOutboundPermit {
    /// Bytes reserved by this permit.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether this permit reserves zero bytes.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Releases the reservation now; dropping afterwards is a no-op.
    pub fn release(mut self) {
        self.take_len();
    }

    fn take_len(&mut self) -> usize {
        let len = self.len;
        self.len = 0;
        self.budget.release(len);
        len
    }
}

impl Drop for GlobalOutboundPermit {
    fn drop(&mut self) {
        self.take_len();
    }
}

/// Shared, process-wide (or explicitly shared) cap on total queued outbound
/// bytes across all player channels using it.
///
/// Cloning is cheap and shares the same underlying counters. Use
/// [`GlobalOutboundBudget::new`] for isolated budgets (tests, embeddings)
/// and [`set_default_global_outbound_budget`] for the process-global default
/// applied by [`outbound_channel`].
#[derive(Clone, Debug)]
pub struct GlobalOutboundBudget {
    inner: Arc<GlobalBudgetInner>,
}

impl GlobalOutboundBudget {
    /// Creates a budget admitting at most `max_bytes` queued bytes in total
    /// (`usize::MAX` effectively disables the global cap), with the default
    /// guaranteed fair floor of `max_bytes / GLOBAL_FAIR_FLOOR_DIVISOR` per
    /// player (see [`GlobalOutboundBudget::fair_floor_bytes`]).
    pub fn new(max_bytes: usize) -> Self {
        Self::new_with_fair_floor(max_bytes, max_bytes / GLOBAL_FAIR_FLOOR_DIVISOR)
    }

    /// Creates a budget with an explicit per-player fair-floor guarantee.
    pub fn new_with_fair_floor(max_bytes: usize, fair_floor_bytes: usize) -> Self {
        Self {
            inner: Arc::new(GlobalBudgetInner {
                used_bytes: AtomicUsize::new(0),
                max_bytes,
                fair_floor_bytes,
                space_available: Arc::new(tokio::sync::Notify::new()),
            }),
        }
    }

    /// Maximum total queued bytes this budget admits.
    pub fn max_bytes(&self) -> usize {
        self.inner.max_bytes
    }

    /// Per-player guaranteed floor: a sender whose queued bytes (including
    /// the frame being admitted) stay at or under this many bytes is
    /// admitted even when the global budget is full. Prevents one slow
    /// client's queue from starving honest players' important packets.
    pub fn fair_floor_bytes(&self) -> usize {
        self.inner.fair_floor_bytes
    }

    /// Bytes currently reserved against this budget.
    pub fn used_bytes(&self) -> usize {
        self.inner.used_bytes.load(Ordering::Relaxed)
    }

    /// Bytes still available under this budget.
    pub fn remaining_bytes(&self) -> usize {
        self.max_bytes().saturating_sub(self.used_bytes())
    }

    /// Reserves `len` bytes if they fit; the permit releases them on drop.
    pub fn try_acquire(&self, len: usize) -> Option<GlobalOutboundPermit> {
        self.inner.try_acquire(len)
    }
}

static DEFAULT_GLOBAL_BUDGET: std::sync::OnceLock<GlobalOutboundBudget> =
    std::sync::OnceLock::new();

/// Returns the process-global default budget, creating it with
/// [`DEFAULT_GLOBAL_OUTBOUND_BYTES`] on first use.
pub fn default_global_outbound_budget() -> GlobalOutboundBudget {
    DEFAULT_GLOBAL_BUDGET
        .get_or_init(|| GlobalOutboundBudget::new(DEFAULT_GLOBAL_OUTBOUND_BYTES))
        .clone()
}

/// Installs the process-global default budget used by [`outbound_channel`].
///
/// Set-once: returns `false` (keeping the existing budget) if a default was
/// already installed/created. It must be called before the first outbound
/// channel is created; keeping a single budget object afterwards guarantees
/// queued frames from before/after can never split accounting across two
/// budgets. The server entry point calls this once from validated config.
pub fn set_default_global_outbound_budget(budget: GlobalOutboundBudget) -> bool {
    DEFAULT_GLOBAL_BUDGET.set(budget).is_ok()
}

/// Installs a process-global default budget of `max_bytes`; see
/// [`set_default_global_outbound_budget`].
pub fn configure_default_global_outbound_budget(max_bytes: usize) -> bool {
    set_default_global_outbound_budget(GlobalOutboundBudget::new(max_bytes))
}

/// One queued frame plus its global-budget permit (released when the frame
/// is dequeued, dropped with the receiver, or dropped after a failed send).
struct QueuedFrame {
    bytes: Bytes,
    global_permit: Option<GlobalOutboundPermit>,
}

/// Bounded, byte-budgeted outbound packet sender with unified session cancellation.
#[derive(Clone)]
pub struct OutboundSender {
    tx: mpsc::Sender<QueuedFrame>,
    queued_bytes: Arc<AtomicUsize>,
    max_bytes: usize,
    cancel_tx: tokio::sync::watch::Sender<bool>,
    space_available: Arc<tokio::sync::Notify>,
    global_budget: Option<Arc<GlobalBudgetInner>>,
    global_space_available: Arc<tokio::sync::Notify>,
    droppable_dropped: Arc<std::sync::atomic::AtomicU64>,
}

/// Receiving half of [`outbound_channel`] that releases byte budget on dequeue.
pub struct OutboundReceiver {
    rx: mpsc::Receiver<QueuedFrame>,
    queued_bytes: Arc<AtomicUsize>,
    space_available: Arc<tokio::sync::Notify>,
}

/// Creates a bounded, byte-budgeted outbound channel paired with a session cancellation token,
/// applying the process-global default budget (see [`GlobalOutboundBudget`]).
pub fn outbound_channel(
    max_messages: usize,
    max_bytes: usize,
) -> (
    OutboundSender,
    OutboundReceiver,
    tokio::sync::watch::Receiver<bool>,
) {
    outbound_channel_inner(
        max_messages,
        max_bytes,
        Some(default_global_outbound_budget().inner),
    )
}

/// Creates an outbound channel applying an explicit shared [`GlobalOutboundBudget`]
/// in addition to the per-player `max_bytes` cap.
pub fn outbound_channel_with_global(
    max_messages: usize,
    max_bytes: usize,
    global: &GlobalOutboundBudget,
) -> (
    OutboundSender,
    OutboundReceiver,
    tokio::sync::watch::Receiver<bool>,
) {
    outbound_channel_inner(max_messages, max_bytes, Some(Arc::clone(&global.inner)))
}

fn outbound_channel_inner(
    max_messages: usize,
    max_bytes: usize,
    global_budget: Option<Arc<GlobalBudgetInner>>,
) -> (
    OutboundSender,
    OutboundReceiver,
    tokio::sync::watch::Receiver<bool>,
) {
    let (tx, rx) = mpsc::channel(max_messages);
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let queued_bytes = Arc::new(AtomicUsize::new(0));
    let space_available = Arc::new(tokio::sync::Notify::new());
    // Always-present notify handle so `send_wait` can select on global space
    // uniformly; with no budget it simply never fires.
    let global_space_available = global_budget.as_ref().map_or_else(
        || Arc::new(tokio::sync::Notify::new()),
        |global| Arc::clone(&global.space_available),
    );
    (
        OutboundSender {
            tx,
            queued_bytes: Arc::clone(&queued_bytes),
            max_bytes,
            cancel_tx,
            space_available: Arc::clone(&space_available),
            global_budget,
            global_space_available,
            droppable_dropped: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        },
        OutboundReceiver {
            rx,
            queued_bytes,
            space_available,
        },
        cancel_rx,
    )
}

impl OutboundSender {
    /// Waits for outbound capacity without disconnecting a player during chunk streaming.
    ///
    /// Waits for both the per-player and the global budget, holds no
    /// reservation while waiting, and aborts promptly on session cancellation.
    pub async fn send_wait(&self, bytes: Bytes) -> bool {
        let len = bytes.len();
        if len > self.max_bytes {
            self.disconnect();
            return false;
        }
        if let Some(global) = &self.global_budget
            && len > global.max_bytes
        {
            tracing::warn!(
                incoming_bytes = len,
                global_max_bytes = global.max_bytes,
                "outbound packet exceeds global outbound byte budget; disconnecting player"
            );
            self.disconnect();
            return false;
        }
        let mut cancelled = self.cancel_tx.subscribe();
        loop {
            let notified = self.space_available.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let global_notified = self.global_space_available.notified();
            tokio::pin!(global_notified);
            global_notified.as_mut().enable();
            if *cancelled.borrow() || self.tx.is_closed() {
                return false;
            }
            if self
                .queued_bytes
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                    used.checked_add(len)
                        .filter(|&total| total <= self.max_bytes)
                })
                .is_ok()
            {
                let mut global_failed = false;
                // Fair-floor admission: this caller's queued total (snapshot
                // taken while holding its own reservation) at/under the
                // floor is admitted even if the global budget is full.
                let player_total = self.queued_bytes.load(Ordering::Relaxed);
                let permit = match &self.global_budget {
                    Some(global) => match Arc::clone(global).try_acquire_fair(len, player_total) {
                        Some(permit) => Some(permit),
                        None => {
                            global_failed = true;
                            None
                        }
                    },
                    None => None,
                };
                if !global_failed {
                    let result = tokio::select! {
                        result = self.tx.send(QueuedFrame { bytes, global_permit: permit }) => result.is_ok(),
                        _ = cancelled.wait_for(|&v| v) => false,
                    };
                    if !result {
                        // Per-player bytes roll back here; global bytes are
                        // released by the permit dropping with the unsent frame.
                        self.queued_bytes.fetch_sub(len, Ordering::Relaxed);
                        self.space_available.notify_waiters();
                    }
                    return result;
                }
                // Global budget full: roll the per-player reservation back
                // and wait (holding nothing) for space in either budget.
                // Deliberately no `notify_waiters` here: reserve+rollback
                // leaves per-player state unchanged, and notifying would
                // instantly wake this task's own already-enabled `notified`
                // future below, turning the wait into a busy-spin that
                // never yields to the receiver that would free global space.
                self.queued_bytes.fetch_sub(len, Ordering::Relaxed);
            }
            tokio::select! {
                _ = &mut notified => {},
                _ = &mut global_notified => {},
                _ = cancelled.wait_for(|&v| v) => return false,
            }
        }
    }

    /// Queues `bytes` if within both message and byte budgets; on overflow, disconnects the session.
    ///
    /// Fair-floor exception: if the global budget is full but this sender's
    /// queued bytes including this frame stay within the budget's
    /// [`GlobalOutboundBudget::fair_floor_bytes`], the frame is admitted
    /// anyway (see module docs).
    pub fn try_send(&self, bytes: Bytes) -> bool {
        self.try_send_inner(bytes, false)
    }

    /// Queues a droppable frame (e.g. a chunk-streaming batch that will be
    /// re-sent when the client catches up) if within both budgets.
    ///
    /// On overflow the frame is dropped -- counted in
    /// [`OutboundSender::droppable_dropped`] and logged rarely -- and the
    /// session is NOT disconnected. Droppable frames never use the fair-floor
    /// guarantee; that reserve exists for important traffic.
    pub fn try_send_droppable(&self, bytes: Bytes) -> bool {
        self.try_send_inner(bytes, true)
    }

    /// Number of droppable frames dropped by [`OutboundSender::try_send_droppable`]
    /// on this channel due to budget pressure.
    pub fn droppable_dropped(&self) -> u64 {
        self.droppable_dropped
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn note_droppable_drop(&self, incoming_bytes: usize, reason: &'static str) {
        let dropped = self
            .droppable_dropped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        if dropped == 1 || dropped.is_multiple_of(1024) {
            tracing::warn!(
                incoming_bytes,
                reason,
                droppable_dropped = dropped,
                "droppable outbound packet dropped under budget pressure"
            );
        }
    }

    fn try_send_inner(&self, bytes: Bytes, droppable: bool) -> bool {
        if *self.cancel_tx.borrow() {
            return false;
        }
        let len = bytes.len();
        let prev = self.queued_bytes.fetch_add(len, Ordering::Relaxed);
        let player_total = prev.saturating_add(len);
        if player_total > self.max_bytes {
            self.queued_bytes.fetch_sub(len, Ordering::Relaxed);
            if droppable {
                self.note_droppable_drop(len, "per_player_byte_budget");
                return false;
            }
            tracing::warn!(
                queued_bytes = prev,
                incoming_bytes = len,
                max_bytes = self.max_bytes,
                "outbound byte budget exceeded; disconnecting player"
            );
            self.disconnect();
            return false;
        }
        let permit = match &self.global_budget {
            Some(global) => {
                // Important frames may use the fair-floor guarantee;
                // droppable frames only fit within the plain global cap.
                let acquired = if droppable {
                    Arc::clone(global).try_acquire(len)
                } else {
                    Arc::clone(global).try_acquire_fair(len, player_total)
                };
                match acquired {
                    Some(permit) => Some(permit),
                    None => {
                        self.queued_bytes.fetch_sub(len, Ordering::Relaxed);
                        if droppable {
                            self.note_droppable_drop(len, "global_byte_budget");
                            return false;
                        }
                        tracing::warn!(
                            queued_bytes = prev,
                            incoming_bytes = len,
                            max_bytes = self.max_bytes,
                            global_used_bytes = global.used_bytes.load(Ordering::Relaxed),
                            global_max_bytes = global.max_bytes,
                            "global outbound byte budget exceeded; disconnecting player"
                        );
                        self.disconnect();
                        return false;
                    }
                }
            }
            None => None,
        };
        match self.tx.try_send(QueuedFrame {
            bytes,
            global_permit: permit,
        }) {
            Ok(()) => true,
            Err(err) => {
                let (frame, is_full) = match err {
                    mpsc::error::TrySendError::Full(frame) => (frame, true),
                    mpsc::error::TrySendError::Closed(frame) => (frame, false),
                };
                let returned_len = frame.bytes.len();
                self.queued_bytes.fetch_sub(returned_len, Ordering::Relaxed);
                if droppable {
                    if is_full {
                        self.note_droppable_drop(returned_len, "message_queue_full");
                    }
                    // `frame` (and its global permit) drops here, releasing
                    // the global reservation exactly once.
                    return false;
                }
                if is_full {
                    tracing::warn!(
                        incoming_bytes = returned_len,
                        "outbound message queue full; disconnecting player"
                    );
                }
                self.disconnect();
                // `frame` (and its global permit) drops here, releasing
                // the global reservation exactly once.
                false
            }
        }
    }

    /// Signals unified cancellation for reader, writer, and session state.
    pub fn disconnect(&self) {
        let _ = self.cancel_tx.send(true);
    }

    /// Returns `true` if this session has been cancelled.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_tx.borrow()
    }

    /// Returns `true` if `self` and `other` target the same underlying player channel.
    pub fn same_channel(&self, other: &Self) -> bool {
        self.tx.same_channel(&other.tx)
    }

    /// Per-player queued bytes currently reserved on this channel.
    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes.load(Ordering::Relaxed)
    }

    /// The shared global budget applied to this channel, if any.
    pub fn global_budget(&self) -> Option<GlobalOutboundBudget> {
        self.global_budget
            .as_ref()
            .map(|inner| GlobalOutboundBudget {
                inner: Arc::clone(inner),
            })
    }
}

impl OutboundReceiver {
    /// Receives the next queued frame and releases its byte budget.
    pub async fn recv(&mut self) -> Option<Bytes> {
        let frame = self.rx.recv().await?;
        let QueuedFrame {
            bytes,
            global_permit,
        } = frame;
        let len = bytes.len();
        self.queued_bytes.fetch_sub(len, Ordering::Relaxed);
        self.space_available.notify_waiters();
        // Release global bytes as part of dequeue, before the caller can
        // immediately reuse the freed budget.
        drop(global_permit);
        Some(bytes)
    }
}

impl Drop for OutboundReceiver {
    fn drop(&mut self) {
        self.rx.close();
        // Drain buffered frames so per-player accounting is settled and
        // each frame's global permit drops (releasing global bytes) instead
        // of leaking with a dead session's queue.
        while let Ok(frame) = self.rx.try_recv() {
            self.queued_bytes
                .fetch_sub(frame.bytes.len(), Ordering::Relaxed);
        }
        self.space_available.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_permit_releases_exactly_once() {
        let budget = GlobalOutboundBudget::new(100);
        let permit = budget.try_acquire(60).expect("60 of 100 fits");
        assert_eq!(permit.len(), 60);
        assert_eq!(budget.used_bytes(), 60);
        assert_eq!(budget.remaining_bytes(), 40);
        assert!(budget.try_acquire(41).is_none(), "41 more exceeds budget");
        assert_eq!(budget.used_bytes(), 60, "failed acquire reserves nothing");

        permit.release();
        assert_eq!(budget.used_bytes(), 0);
        // Explicit release followed by drop (inside `release`) must not
        // double-release: the full budget is available again, no more.
        assert!(budget.try_acquire(100).is_some());
    }

    #[test]
    fn global_permit_drop_releases() {
        let budget = GlobalOutboundBudget::new(10);
        {
            let _permit = budget.try_acquire(10).expect("exact fit");
            assert!(budget.try_acquire(1).is_none());
        }
        assert_eq!(budget.used_bytes(), 0);
        assert!(budget.try_acquire(10).is_some());
    }

    #[tokio::test]
    async fn global_budget_try_send_rejects_disconnects_and_releases_on_drain() {
        let budget = GlobalOutboundBudget::new(100);
        let (tx1, mut rx1, _c1) = outbound_channel_with_global(16, 1_000, &budget);
        let (tx2, _rx2, _c2) = outbound_channel_with_global(16, 1_000, &budget);

        assert!(tx1.try_send(Bytes::from(vec![1u8; 60])));
        assert_eq!(budget.used_bytes(), 60);
        assert_eq!(tx1.queued_bytes(), 60);

        // 60 + 50 > 100 globally: tx2 is rejected and disconnected, and its
        // per-player reservation is rolled back (no leak on either budget).
        assert!(!tx2.try_send(Bytes::from(vec![2u8; 50])));
        assert!(tx2.is_cancelled());
        assert_eq!(tx2.queued_bytes(), 0);
        assert_eq!(budget.used_bytes(), 60);

        // Draining tx1's queue releases both budgets exactly once.
        assert_eq!(rx1.recv().await.unwrap().len(), 60);
        assert_eq!(tx1.queued_bytes(), 0);
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.remaining_bytes(), 100);
    }

    #[tokio::test]
    async fn global_budget_releases_on_receiver_drop() {
        let budget = GlobalOutboundBudget::new(100);
        let (tx1, rx1, _c1) = outbound_channel_with_global(16, 1_000, &budget);
        let (tx2, _rx2, _c2) = outbound_channel_with_global(16, 1_000, &budget);

        assert!(tx1.try_send(Bytes::from(vec![1u8; 40])));
        assert!(tx1.try_send(Bytes::from(vec![2u8; 40])));
        assert_eq!(budget.used_bytes(), 80);
        assert!(!tx2.try_send(Bytes::from(vec![3u8; 30])));

        // Dropping the receiver with frames still buffered must release
        // their global permits rather than leaking them forever.
        drop(rx1);
        assert_eq!(budget.used_bytes(), 0);

        let (tx3, _rx3, _c3) = outbound_channel_with_global(16, 1_000, &budget);
        assert!(tx3.try_send(Bytes::from(vec![4u8; 90])));
        assert_eq!(budget.used_bytes(), 90);
    }

    #[tokio::test]
    async fn global_budget_send_wait_waits_then_succeeds_after_drain() {
        let budget = GlobalOutboundBudget::new(100);
        let (tx1, mut rx1, _c1) = outbound_channel_with_global(16, 1_000, &budget);
        let (tx2, mut rx2, _c2) = outbound_channel_with_global(16, 1_000, &budget);

        assert!(tx1.try_send(Bytes::from(vec![1u8; 60])));

        let waiter_tx = tx2.clone();
        let waiter =
            tokio::spawn(async move { waiter_tx.send_wait(Bytes::from(vec![2u8; 50])).await });
        // Let the spawned task run until it blocks on the global budget.
        // `yield_now` is scheduling, not timing: the task must be pending
        // on the notify once polled, regardless of wall-clock.
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert!(
            !waiter.is_finished(),
            "50 bytes cannot fit alongside 60/100"
        );
        assert_eq!(budget.used_bytes(), 60, "waiter holds no reservation");

        // Draining frees global space and wakes the waiter deterministically.
        assert_eq!(rx1.recv().await.unwrap().len(), 60);
        assert!(waiter.await.unwrap(), "send_wait succeeds after drain");
        assert_eq!(budget.used_bytes(), 50);

        assert_eq!(rx2.recv().await.unwrap().len(), 50);
        assert_eq!(budget.used_bytes(), 0);
    }

    #[tokio::test]
    async fn global_budget_send_wait_cancels_without_leaking() {
        let budget = GlobalOutboundBudget::new(100);
        let (tx1, mut rx1, _c1) = outbound_channel_with_global(16, 1_000, &budget);
        let (tx2, _rx2, _c2) = outbound_channel_with_global(16, 1_000, &budget);

        assert!(tx1.try_send(Bytes::from(vec![1u8; 60])));

        let waiter_tx = tx2.clone();
        let waiter =
            tokio::spawn(async move { waiter_tx.send_wait(Bytes::from(vec![2u8; 50])).await });
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());

        tx2.disconnect();
        assert!(!waiter.await.unwrap(), "cancelled send_wait returns false");
        assert_eq!(budget.used_bytes(), 60, "cancelled waiter reserved nothing");

        assert_eq!(rx1.recv().await.unwrap().len(), 60);
        assert_eq!(budget.used_bytes(), 0);
    }

    #[tokio::test]
    async fn send_wait_rejects_frame_larger_than_global_budget() {
        let budget = GlobalOutboundBudget::new(10);
        let (tx, _rx, _c) = outbound_channel_with_global(16, 1_000, &budget);
        // Larger than the whole global budget: can never fit even when empty.
        assert!(!tx.send_wait(Bytes::from(vec![1u8; 11])).await);
        assert!(tx.is_cancelled());
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(tx.queued_bytes(), 0);
    }

    #[tokio::test]
    async fn explicit_budgets_are_isolated_between_channel_groups() {
        let small = GlobalOutboundBudget::new(10);
        let large = GlobalOutboundBudget::new(1_000);
        let (tx_small, mut rx_small, _cs) = outbound_channel_with_global(16, 1_000, &small);
        let (tx_large, mut rx_large, _cl) = outbound_channel_with_global(16, 1_000, &large);

        assert!(tx_small.try_send(Bytes::from(vec![1u8; 10])));
        assert!(!tx_small.try_send(Bytes::from(vec![2u8; 1])));
        // The other budget group is unaffected by the small budget filling.
        assert!(tx_large.try_send(Bytes::from(vec![3u8; 10])));

        assert_eq!(rx_small.recv().await.unwrap().len(), 10);
        assert_eq!(rx_large.recv().await.unwrap().len(), 10);
        assert_eq!(small.used_bytes(), 0);
        assert_eq!(large.used_bytes(), 0);
    }

    #[test]
    fn default_fair_floor_is_global_over_sixteen() {
        assert_eq!(GlobalOutboundBudget::new(1600).fair_floor_bytes(), 100);
        assert_eq!(
            GlobalOutboundBudget::new(DEFAULT_GLOBAL_OUTBOUND_BYTES).fair_floor_bytes(),
            16 * 1024 * 1024
        );
        assert_eq!(GlobalOutboundBudget::new(10).fair_floor_bytes(), 0);
    }

    #[tokio::test]
    async fn fair_floor_admits_honest_player_when_global_full() {
        let budget = GlobalOutboundBudget::new_with_fair_floor(100, 25);
        let (tx_slow, _rx_slow, _c_slow) = outbound_channel_with_global(16, 1_000, &budget);
        let (tx_honest, mut rx_honest, _c2) = outbound_channel_with_global(16, 1_000, &budget);

        // A slow client fills the entire global budget.
        assert!(tx_slow.try_send(Bytes::from(vec![1u8; 100])));
        assert_eq!(budget.used_bytes(), 100);

        // The honest player's important packet stays within its 25-byte
        // fair floor, so it is admitted over the full global budget instead
        // of disconnecting the honest player for the slow one's backlog.
        assert!(tx_honest.try_send(Bytes::from(vec![2u8; 20])));
        assert!(!tx_honest.is_cancelled());
        assert_eq!(budget.used_bytes(), 120, "floor admission overshoots cap");
        assert_eq!(tx_honest.queued_bytes(), 20);

        // Above the floor the guarantee ends: another 10 bytes (total 30)
        // no longer fits and the important path disconnects as before.
        assert!(!tx_honest.try_send(Bytes::from(vec![3u8; 10])));
        assert!(tx_honest.is_cancelled());
        assert_eq!(tx_honest.queued_bytes(), 20, "rejected frame rolled back");
        assert_eq!(budget.used_bytes(), 120);

        assert_eq!(rx_honest.recv().await.unwrap().len(), 20);
        assert_eq!(budget.used_bytes(), 100);
    }

    #[tokio::test]
    async fn droppable_dropped_without_disconnect_under_pressure() {
        let budget = GlobalOutboundBudget::new_with_fair_floor(100, 25);
        let (tx_blocker, mut rx_blocker, _c1) = outbound_channel_with_global(16, 1_000, &budget);
        let (tx, mut rx, _c2) = outbound_channel_with_global(16, 1_000, &budget);

        assert!(tx_blocker.try_send(Bytes::from(vec![1u8; 100])));
        // Global budget full: a droppable chunk batch is dropped, counted,
        // and the session stays alive (important traffic still flows).
        assert!(!tx.try_send_droppable(Bytes::from(vec![2u8; 10])));
        assert!(!tx.is_cancelled());
        assert_eq!(tx.droppable_dropped(), 1);
        assert_eq!(tx.queued_bytes(), 0, "dropped frame reserves nothing");
        assert_eq!(budget.used_bytes(), 100);

        // Even a tiny droppable frame does not consume the fair floor.
        assert!(!tx.try_send_droppable(Bytes::from(vec![3u8; 1])));
        assert_eq!(tx.droppable_dropped(), 2);

        // After the blocker drains, droppable traffic flows again.
        assert_eq!(rx_blocker.recv().await.unwrap().len(), 100);
        assert!(tx.try_send_droppable(Bytes::from(vec![4u8; 40])));
        assert_eq!(rx.recv().await.unwrap().len(), 40);
        assert_eq!(budget.used_bytes(), 0);
    }

    #[tokio::test]
    async fn droppable_over_per_player_cap_drops_without_disconnect() {
        let (tx, _rx, _c) = outbound_channel(16, 10);
        assert!(!tx.try_send_droppable(Bytes::from(vec![1u8; 11])));
        assert!(!tx.is_cancelled());
        assert_eq!(tx.droppable_dropped(), 1);
        assert_eq!(tx.queued_bytes(), 0);
    }

    #[test]
    fn chat_bucket_burst_then_refill() {
        // Chat-shaped bucket (see play loop): burst 3, refill 2/s.
        // (Bucket first: its refill epoch must not postdate `t0`.)
        let mut bucket = TokenBucket::new(3.0, 2.0);
        let t0 = std::time::Instant::now();
        assert!(bucket.try_take_at(1.0, t0));
        assert!(bucket.try_take_at(1.0, t0));
        assert!(bucket.try_take_at(1.0, t0));
        assert!(!bucket.try_take_at(1.0, t0), "burst exhausted");
        assert_eq!(bucket.denied(), 1);

        // Half a second refills exactly one message.
        let t1 = t0 + std::time::Duration::from_millis(500);
        assert!(bucket.try_take_at(1.0, t1));
        assert!(!bucket.try_take_at(1.0, t1));

        // A long idle does not accumulate beyond the burst capacity.
        let t2 = t1 + std::time::Duration::from_secs(60);
        assert_eq!(bucket.available_at(t2), 3.0);
        assert!(bucket.try_take_at(3.0, t2));
    }

    #[test]
    fn token_bucket_denied_attempt_deducts_nothing() {
        let t0 = std::time::Instant::now();
        let mut bucket = TokenBucket::new(2.0, 1.0);
        assert!(!bucket.try_take_at(3.0, t0), "cost above capacity");
        assert_eq!(bucket.available_at(t0), 2.0);
        assert!(bucket.try_take_at(2.0, t0));
        assert_eq!(bucket.denied(), 1);
    }
}
