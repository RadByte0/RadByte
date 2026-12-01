//! Bounded per-player outbound packet queue.

use super::*;

/// Maximum queued outbound bytes per player before disconnecting.
pub const MAX_PLAYER_OUTBOUND_BYTES: usize = 64 * 1024 * 1024;

/// Bounded, byte-budgeted outbound packet sender with unified session cancellation.
#[derive(Clone)]
pub struct OutboundSender {
    tx: mpsc::Sender<Bytes>,
    queued_bytes: Arc<AtomicUsize>,
    max_bytes: usize,
    cancel_tx: tokio::sync::watch::Sender<bool>,
    space_available: Arc<tokio::sync::Notify>,
}

/// Receiving half of [`outbound_channel`] that releases byte budget on dequeue.
pub struct OutboundReceiver {
    rx: mpsc::Receiver<Bytes>,
    queued_bytes: Arc<AtomicUsize>,
    space_available: Arc<tokio::sync::Notify>,
}

/// Creates a bounded, byte-budgeted outbound channel paired with a session cancellation token.
pub fn outbound_channel(
    max_messages: usize,
    max_bytes: usize,
) -> (
    OutboundSender,
    OutboundReceiver,
    tokio::sync::watch::Receiver<bool>,
) {
    let (tx, rx) = mpsc::channel(max_messages);
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let queued_bytes = Arc::new(AtomicUsize::new(0));
    let space_available = Arc::new(tokio::sync::Notify::new());
    (
        OutboundSender {
            tx,
            queued_bytes: Arc::clone(&queued_bytes),
            max_bytes,
            cancel_tx,
            space_available: Arc::clone(&space_available),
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
    pub async fn send_wait(&self, bytes: Bytes) -> bool {
        let len = bytes.len();
        if len > self.max_bytes {
            self.disconnect();
            return false;
        }
        let mut cancelled = self.cancel_tx.subscribe();
        loop {
            let notified = self.space_available.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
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
                let result = tokio::select! {
                    result = self.tx.send(bytes) => result.is_ok(),
                    _ = cancelled.wait_for(|&v| v) => false,
                };
                if !result {
                    self.queued_bytes.fetch_sub(len, Ordering::Relaxed);
                    self.space_available.notify_waiters();
                }
                return result;
            }
            tokio::select! {
                _ = &mut notified => {},
                _ = cancelled.wait_for(|&v| v) => return false,
            }
        }
    }
    /// Queues `bytes` if within both message and byte budgets; on overflow, disconnects the session.
    pub fn try_send(&self, bytes: Bytes) -> bool {
        if *self.cancel_tx.borrow() {
            return false;
        }
        let len = bytes.len();
        let prev = self.queued_bytes.fetch_add(len, Ordering::Relaxed);
        if prev.saturating_add(len) > self.max_bytes {
            self.queued_bytes.fetch_sub(len, Ordering::Relaxed);
            tracing::warn!(
                queued_bytes = prev,
                incoming_bytes = len,
                max_bytes = self.max_bytes,
                "outbound byte budget exceeded; disconnecting player"
            );
            self.disconnect();
            return false;
        }
        match self.tx.try_send(bytes) {
            Ok(()) => true,
            Err(err) => {
                let is_full = matches!(err, mpsc::error::TrySendError::Full(_));
                let returned_len = match err {
                    mpsc::error::TrySendError::Full(b) | mpsc::error::TrySendError::Closed(b) => {
                        b.len()
                    }
                };
                self.queued_bytes.fetch_sub(returned_len, Ordering::Relaxed);
                if is_full {
                    tracing::warn!(
                        incoming_bytes = returned_len,
                        "outbound message queue full; disconnecting player"
                    );
                }
                self.disconnect();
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
}

impl OutboundReceiver {
    /// Receives the next queued frame and releases its byte budget.
    pub async fn recv(&mut self) -> Option<Bytes> {
        let bytes = self.rx.recv().await?;
        self.queued_bytes.fetch_sub(bytes.len(), Ordering::Relaxed);
        self.space_available.notify_waiters();
        Some(bytes)
    }
}

impl Drop for OutboundReceiver {
    fn drop(&mut self) {
        self.rx.close();
        self.space_available.notify_waiters();
    }
}
