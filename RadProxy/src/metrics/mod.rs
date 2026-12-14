//! Counters used by the proxy and its metrics endpoint.
//!
//! Replacement authored in this chat on 2026-11-15 from the required public
//! field/method contract and Rust's documented atomic operations. No upstream
//! implementation was pasted into this replacement. The previous implementation
//! was visible during review, so this is not a formal clean-room claim or a legal
//! clearance. Its archived copy remains in `NU/RadProxy/src/metrics/mod.rs`.
//!
//! API reference: <https://doc.rust-lang.org/std/sync/atomic/>

pub mod http;

use std::sync::atomic::{AtomicU64, Ordering};

/// Aligns a hot counter to its own cache line so adjacent counters
/// updated from different threads do not share one (false sharing).
#[repr(align(64))]
#[derive(Debug, Default)]
pub struct CachePadded<T>(T);

impl<T> std::ops::Deref for CachePadded<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

// Declare each event once so the live counter and exported reading stay aligned.
macro_rules! counter_schema {
    (@counter_ty) => { AtomicU64 };
    (@counter_ty padded) => { CachePadded<AtomicU64> };
    ($($field:ident => $description:literal $(@ $padded:ident)?),+ $(,)?) => {
        /// Independently updated event totals belonging to one proxy instance.
        #[derive(Debug, Default)]
        pub struct ProxyMetrics {
            $(
                #[doc = $description]
                pub $field: counter_schema!(@counter_ty $($padded)?),
            )+
        }

        /// Observed totals. Individual reads are atomic; the whole set is not a transaction.
        #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
        pub struct MetricsSnapshot {
            $(#[doc = $description] pub $field: u64,)+
        }

        impl ProxyMetrics {
            /// Reads the totals without using them to synchronize application state.
            #[must_use]
            pub fn snapshot(&self) -> MetricsSnapshot {
                MetricsSnapshot { $($field: self.$field.load(Ordering::Relaxed),)+ }
            }
        }
    };
}

counter_schema! {
    total_connections => "Accepted TCP connections.",
    blocked_by_filter => "Rejected connections attributed to the IP filter.",
    blocked_by_radon => "Rejected connections attributed to extensions.",
    status_pings => "Handled server-list requests.",
    server_switches => "Completed changes of backend server.",
    bytes_in => "Total inbound bytes forwarded." @padded,
    bytes_out => "Total outbound bytes forwarded." @padded,
    packets_in => "Total inbound packets forwarded." @padded,
    packets_out => "Total outbound packets forwarded." @padded,
    held_sessions => "Currently held sessions awaiting backend recovery.",
    rtt_sum_ms => "Cumulative KeepAlive RTT samples in milliseconds.",
    rtt_samples => "Total KeepAlive RTT samples recorded.",
    reconnect_seamless_ok => "Completed silent reconnects without StartConfiguration.",
    reconnect_seamless_fallback_hash =>
        "Silent reconnects that fell back to fast_reconfigure due to config/registry/pack hash change.",
    reconnect_seamless_fallback_challenge =>
        "Silent reconnects that fell back due to unknown challenge, cap overflow, or backend error.",
    reconnect_fast_reconfig_ok => "Completed accelerated StartConfiguration reconnects.",
}

impl ProxyMetrics {
    /// Adds one accepted connection to this instance's total.
    pub fn record_connection(&self) {
        let _ = self.total_connections.fetch_add(1, Ordering::Relaxed);
    }

    /// Adds one handled server-list request to this instance's total.
    pub fn record_status_ping(&self) {
        let _ = self.status_pings.fetch_add(1, Ordering::Relaxed);
    }

    /// Records `bytes` received from clients.
    #[allow(dead_code)]
    pub fn record_bytes_in(&self, bytes: u64) {
        let _ = self.bytes_in.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Records `bytes` sent to clients.
    #[allow(dead_code)]
    pub fn record_bytes_out(&self, bytes: u64) {
        let _ = self.bytes_out.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Records one inbound packet.
    #[allow(dead_code)]
    pub fn record_packet_in(&self) {
        let _ = self.packets_in.fetch_add(1, Ordering::Relaxed);
    }

    /// Records one outbound packet.
    #[allow(dead_code)]
    pub fn record_packet_out(&self) {
        let _ = self.packets_out.fetch_add(1, Ordering::Relaxed);
    }

    /// Records a KeepAlive round-trip time sample in milliseconds.
    #[allow(dead_code)]
    pub fn record_rtt_ms(&self, ms: u64) {
        let _ = self.rtt_sum_ms.fetch_add(ms, Ordering::Relaxed);
        let _ = self.rtt_samples.fetch_add(1, Ordering::Relaxed);
    }

    /// Records one completed silent (seamless) reconnect.
    #[allow(dead_code)] // called by the reconnect engine integration
    pub fn record_reconnect_seamless_ok(&self) {
        let _ = self.reconnect_seamless_ok.fetch_add(1, Ordering::Relaxed);
    }

    /// Records one silent reconnect that fell back due to a config hash change.
    #[allow(dead_code)] // called by the reconnect engine integration
    pub fn record_reconnect_seamless_fallback_hash(&self) {
        let _ = self
            .reconnect_seamless_fallback_hash
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Records one silent reconnect that fell back due to a challenge/cap/backend error.
    #[allow(dead_code)] // called by the reconnect engine integration
    pub fn record_reconnect_seamless_fallback_challenge(&self) {
        let _ = self
            .reconnect_seamless_fallback_challenge
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Records one completed accelerated (fast reconfigure) reconnect.
    #[allow(dead_code)] // called by the reconnect engine integration
    pub fn record_reconnect_fast_reconfig_ok(&self) {
        let _ = self
            .reconnect_fast_reconfig_ok
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Returns the average recorded KeepAlive RTT in milliseconds (0 if no samples).
    #[must_use]
    pub fn average_rtt_ms(&self) -> u64 {
        let samples = self.rtt_samples.load(Ordering::Relaxed);
        self.rtt_sum_ms
            .load(Ordering::Relaxed)
            .checked_div(samples)
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_events_immediately_and_keeps_instances_separate() {
        let active = ProxyMetrics::default();
        let idle = ProxyMetrics::default();
        active.record_connection();
        active.record_status_ping();
        assert_eq!(
            active.snapshot(),
            MetricsSnapshot {
                total_connections: 1,
                status_pings: 1,
                ..MetricsSnapshot::default()
            }
        );
        assert_eq!(idle.snapshot(), MetricsSnapshot::default());
    }

    #[test]
    fn exports_counters_updated_by_existing_callers() {
        let counters = ProxyMetrics::default();
        counters.blocked_by_filter.fetch_add(3, Ordering::Relaxed);
        counters.blocked_by_radon.fetch_add(5, Ordering::Relaxed);
        counters.server_switches.fetch_add(7, Ordering::Relaxed);
        assert_eq!(
            counters.snapshot(),
            MetricsSnapshot {
                blocked_by_filter: 3,
                blocked_by_radon: 5,
                server_switches: 7,
                ..MetricsSnapshot::default()
            }
        );
    }

    #[test]
    fn retains_events_from_threads_after_they_exit() {
        let counters = ProxyMetrics::default();
        std::thread::scope(|workers| {
            for _ in 0..6 {
                workers.spawn(|| {
                    for _ in 0..37 {
                        counters.record_connection();
                        counters.record_status_ping();
                    }
                });
            }
        });
        assert_eq!(counters.snapshot().total_connections, 222);
        assert_eq!(counters.snapshot().status_pings, 222);
    }
}
