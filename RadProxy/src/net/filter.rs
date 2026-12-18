//! Anti-bot connection rate limiter and per-IP concurrency guard.

use std::hash::{Hash, Hasher};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex as ParkingMutex;
use rustc_hash::{FxHashMap, FxHasher};

const SHARD_COUNT: usize = 64;

#[derive(Debug)]
struct IpEntry {
    active: usize,
    window_start: Instant,
    window_count: u32,
}

/// The /48 aggregate key for a native IPv6 address already canonicalized to
/// its /64 network address. `None` for IPv4 (including mapped IPv6), which
/// has no /48 aggregate.
fn slash48_key(ip: IpAddr) -> Option<Ipv6Addr> {
    let IpAddr::V6(v6) = ip else {
        return None;
    };
    let octets = v6.octets();
    let mut network = [0u8; 16];
    network[..6].copy_from_slice(&octets[..6]);
    Some(Ipv6Addr::from(network))
}

/// Thread-safe per-IP connection filter and rate limiter.
pub struct IpFilter {
    max_connections_per_ip: AtomicUsize,
    rate_limit_per_sec: AtomicU32,
    shards: Vec<ParkingMutex<FxHashMap<IpAddr, IpEntry>>>,
    /// IPv6 /48 aggregates (four times the /64 concurrency allowance), so an
    /// attacker cannot multiply the per-/64 allowance by rotating /64s
    /// inside one /48.
    group48_shards: Vec<ParkingMutex<FxHashMap<Ipv6Addr, usize>>>,
    /// Gates the O(shard) prune scan to ~1 in 256 acquires.
    prune_counter: AtomicU64,
}

impl IpFilter {
    /// Creates a new [`IpFilter`] with the given per-IP limits (`0` disables a limit).
    #[must_use]
    pub fn new(max_connections_per_ip: usize, rate_limit_per_sec: u32) -> Self {
        let shards = (0..SHARD_COUNT)
            .map(|_| ParkingMutex::new(FxHashMap::default()))
            .collect();
        let group48_shards = (0..SHARD_COUNT)
            .map(|_| ParkingMutex::new(FxHashMap::default()))
            .collect();
        Self {
            max_connections_per_ip: AtomicUsize::new(max_connections_per_ip),
            rate_limit_per_sec: AtomicU32::new(rate_limit_per_sec),
            shards,
            group48_shards,
            prune_counter: AtomicU64::new(0),
        }
    }

    #[inline]
    fn shard_for(&self, ip: IpAddr) -> &ParkingMutex<FxHashMap<IpAddr, IpEntry>> {
        let mut hasher = FxHasher::default();
        ip.hash(&mut hasher);
        &self.shards[(hasher.finish() as usize) % SHARD_COUNT]
    }

    #[inline]
    fn group48_shard_for(&self, key: Ipv6Addr) -> &ParkingMutex<FxHashMap<Ipv6Addr, usize>> {
        let mut hasher = FxHasher::default();
        key.hash(&mut hasher);
        &self.group48_shards[(hasher.finish() as usize) % SHARD_COUNT]
    }

    /// Attempts to admit a new connection from `ip`.
    ///
    /// Returns `Some(IpConnectionGuard)` on success (which automatically releases the
    /// active connection slot on drop), or `None` if rate-limited or over the concurrency cap.
    /// Updates limits in place (hot reload): takes effect for the next
    /// `try_acquire` on every shard without replacing the filter.
    pub fn set_limits(&self, max_connections_per_ip: usize, rate_limit_per_sec: u32) {
        self.max_connections_per_ip
            .store(max_connections_per_ip, Ordering::Relaxed);
        self.rate_limit_per_sec
            .store(rate_limit_per_sec, Ordering::Relaxed);
    }

    pub fn try_acquire(self: &Arc<Self>, ip: IpAddr) -> Option<IpConnectionGuard> {
        // Canonicalize so IPv4-mapped IPv6 peers share the IPv4 bucket
        // and native IPv6 peers share their /64 bucket (rotation within
        // one /64 must not reset per-IP limits).
        let ip = crate::config::canonical_ip(ip);
        let max_connections_per_ip = self.max_connections_per_ip.load(Ordering::Relaxed);
        let rate_limit_per_sec = self.rate_limit_per_sec.load(Ordering::Relaxed);
        if max_connections_per_ip == 0 && rate_limit_per_sec == 0 {
            return Some(IpConnectionGuard {
                filter: None,
                ip,
                group48: None,
            });
        }

        let now = Instant::now();
        let group48 = slash48_key(ip);
        let mut map = self.shard_for(ip).lock();

        // Periodically prune stale idle entries to prevent unbounded memory growth under flood.
        // Gated by a global counter: scanning the whole shard on every
        // acquire over the threshold is O(shard) per connection attempt.
        if map.len() > 256
            && self
                .prune_counter
                .fetch_add(1, Ordering::Relaxed)
                .is_multiple_of(256)
        {
            map.retain(|_, v| {
                v.active > 0 || now.duration_since(v.window_start) < Duration::from_secs(5)
            });
        }

        let entry = map.entry(ip).or_insert(IpEntry {
            active: 0,
            window_start: now,
            window_count: 0,
        });

        if now.duration_since(entry.window_start) >= Duration::from_secs(1) {
            entry.window_start = now;
            entry.window_count = 0;
        }

        if rate_limit_per_sec > 0 && entry.window_count >= rate_limit_per_sec {
            return None;
        }

        if max_connections_per_ip > 0 && entry.active >= max_connections_per_ip {
            return None;
        }

        // IPv6 /48 aggregate, at four times the /64 allowance. Locked after
        // the /64 shard (fixed order) so concurrent acquires cannot
        // deadlock, and only for native IPv6. The aggregate exists solely to
        // enforce the per-IP concurrency cap: with
        // `max_connections_per_ip == 0` there is nothing to enforce, so it
        // is neither checked nor populated (the /64 entry above still
        // applies the rate limit). Release uses the key recorded in the
        // guard, so untracked aggregates are never touched on drop.
        let mut group48_guard = if max_connections_per_ip > 0 {
            group48.map(|key| (key, self.group48_shard_for(key).lock()))
        } else {
            None
        };
        if let Some((key, aggregate)) = group48_guard.as_mut()
            && aggregate.get(key).copied().unwrap_or(0) >= max_connections_per_ip.saturating_mul(4)
        {
            return None;
        }
        let tracked48 = group48_guard.as_ref().map(|(key, _)| *key);

        entry.window_count += 1;
        entry.active += 1;
        if let Some((key, aggregate)) = group48_guard.as_mut() {
            *aggregate.entry(*key).or_insert(0) += 1;
        }

        Some(IpConnectionGuard {
            filter: Some(Arc::clone(self)),
            ip,
            group48: tracked48,
        })
    }

    fn release(&self, ip: IpAddr, group48: Option<Ipv6Addr>) {
        let mut map = self.shard_for(ip).lock();
        if let Some(entry) = map.get_mut(&ip) {
            entry.active = entry.active.saturating_sub(1);
            if entry.active == 0
                && Instant::now().duration_since(entry.window_start) >= Duration::from_secs(5)
            {
                map.remove(&ip);
            }
        }
        if let Some(key) = group48 {
            let mut aggregate = self.group48_shard_for(key).lock();
            if let Some(count) = aggregate.get_mut(&key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    aggregate.remove(&key);
                }
            }
        }
    }
}

/// RAII guard that releases an IP's active connection slot when dropped.
pub struct IpConnectionGuard {
    filter: Option<Arc<IpFilter>>,
    ip: IpAddr,
    group48: Option<Ipv6Addr>,
}

impl Drop for IpConnectionGuard {
    fn drop(&mut self) {
        if let Some(filter) = &self.filter {
            filter.release(self.ip, self.group48);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_and_concurrency_enforced() {
        let filter = Arc::new(IpFilter::new(2, 3));
        let ip: IpAddr = "127.0.0.1".parse().unwrap();

        let g1 = filter.try_acquire(ip).unwrap();
        let g2 = filter.try_acquire(ip).unwrap();
        // Exceeds max_connections_per_ip = 2.
        assert!(filter.try_acquire(ip).is_none());

        drop(g1);
        drop(g2);

        // 3rd attempt in same second succeeds, 4th hits rate_limit_per_sec = 3.
        let _g3 = filter.try_acquire(ip).unwrap();
        assert!(filter.try_acquire(ip).is_none());
    }

    #[test]
    fn ipv6_addresses_in_same_slash64_share_limits() {
        // Concurrency cap 1: two different addresses in one /64 share it.
        let filter = Arc::new(IpFilter::new(1, 0));
        let a: IpAddr = "2001:db8:1234:5678:9abc:def0:1111:2222".parse().unwrap();
        let b: IpAddr = "2001:db8:1234:5678:ffff:eeee:3333:4444".parse().unwrap();
        let _g = filter.try_acquire(a).unwrap();
        assert!(
            filter.try_acquire(b).is_none(),
            "same /64 must share the concurrency bucket"
        );
    }

    #[test]
    fn ipv6_addresses_in_different_slash64_are_independent() {
        let filter = Arc::new(IpFilter::new(1, 0));
        let a: IpAddr = "2001:db8:1234:5678:9abc:def0:1111:2222".parse().unwrap();
        let other: IpAddr = "2001:db8:1234:5679:9abc:def0:1111:2222".parse().unwrap();
        let _g1 = filter.try_acquire(a).unwrap();
        let _g2 = filter
            .try_acquire(other)
            .expect("different /64 must have its own bucket");
    }

    #[test]
    fn ipv4_and_mapped_ipv6_share_bucket() {
        let filter = Arc::new(IpFilter::new(1, 0));
        let v4: IpAddr = "203.0.113.7".parse().unwrap();
        let mapped: IpAddr = "::ffff:203.0.113.7".parse().unwrap();
        let _g = filter.try_acquire(v4).unwrap();
        assert!(filter.try_acquire(mapped).is_none());
        let _g2 = filter
            .try_acquire("203.0.113.8".parse().unwrap())
            .expect("different IPv4 is independent");
    }
}

#[cfg(test)]
mod slash48_tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn ipv6_slash48_aggregate_caps_at_four_times_slash64() {
        let filter = Arc::new(IpFilter::new(1, 0));
        let mut guards = Vec::new();
        for i in 0..4u16 {
            let addr = ip(&format!("2001:db8:1234:{:x}::1", 0x5600 + i));
            guards.push(
                filter
                    .try_acquire(addr)
                    .expect("first four /64s inside one /48 are allowed"),
            );
        }
        let fifth = ip("2001:db8:1234:56ff::1");
        assert!(
            filter.try_acquire(fifth).is_none(),
            "a fifth /64 inside the same /48 exceeds four times the /64 allowance"
        );
        drop(guards);
        assert!(
            filter.try_acquire(fifth).is_some(),
            "released slots free the /48 aggregate"
        );
    }

    #[test]
    fn ipv6_slash48_aggregates_are_independent() {
        let filter = Arc::new(IpFilter::new(1, 0));
        let mut guards = Vec::new();
        for i in 0..4u16 {
            let addr = ip(&format!("2001:db8:1234:{:x}::1", 0x5600 + i));
            guards.push(filter.try_acquire(addr).unwrap());
        }
        assert!(
            filter.try_acquire(ip("2001:db8:9999::1")).is_some(),
            "another /48 has its own aggregate"
        );
        drop(guards);
    }

    #[test]
    fn zero_concurrency_cap_skips_slash48_tracking() {
        // Rate limiting only: the /48 aggregate enforces the concurrency
        // cap, so it must stay empty and be released as a no-op.
        let filter = Arc::new(IpFilter::new(0, 10));
        let addr = ip("2001:db8:1234:5678::1");
        let key = slash48_key(crate::config::canonical_ip(addr)).unwrap();
        let guard = filter.try_acquire(addr).unwrap();
        assert!(
            filter.group48_shard_for(key).lock().is_empty(),
            "no /48 aggregate is tracked when the concurrency cap is disabled"
        );
        drop(guard);
        assert!(filter.group48_shard_for(key).lock().is_empty());
    }
}
