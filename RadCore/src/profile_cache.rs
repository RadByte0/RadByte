//! Persistent cache for profiles that have already passed an authenticated login.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::packet::login::GameProfileProperty;

const CACHE_SCHEMA: u32 = 1;

/// Maximum size of `profile_cache.json` read on load (plan 5.2).
///
/// A legitimate cache (one small signed-textures entry per known profile)
/// is orders of magnitude smaller; anything larger is treated like a
/// missing/malformed cache (empty) instead of being read unbounded.
const MAX_PROFILE_CACHE_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum number of profiles retained in memory (plan 7.2).
///
/// Accesses happen per login, so maintaining a plain access-order deque
/// (front = least recently used) is cheap; eviction runs on insert and
/// the persisted snapshot naturally reflects the trimmed set on the next
/// whole-snapshot write.
const MAX_CACHED_PROFILES: usize = 4096;

/// Suffix source for temporary files; keeps concurrent writers in one process apart.
static NEXT_WRITE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedProfile {
    uuid: Uuid,
    username: String,
    properties: Vec<GameProfileProperty>,
    cached_at: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    profiles: Vec<CachedProfile>,
}

/// Mutable state shared between a [`ProfileCache`] and its writer thread.
#[derive(Default)]
struct CacheState {
    profiles: HashMap<Uuid, CachedProfile>,
    /// Access order, front = least recently used (plan 7.2). Kept in sync
    /// by [`CacheState::record_access`]; entries evicted from `profiles`
    /// are dropped from the front by [`CacheState::evict_overflow`].
    access_order: VecDeque<Uuid>,
    /// Bumped for every in-memory update that still has to reach disk.
    generation: u64,
    /// Highest generation whose disk write has been attempted (successfully or not).
    attempted_generation: u64,
    /// Number of snapshot writes performed; lets tests observe coalescing.
    write_count: usize,
    /// Message of the most recent failed write, cleared by the next successful one.
    last_error: Option<String>,
    /// Set once the cache is being dropped and the writer should exit.
    shutdown: bool,
}

impl CacheState {
    /// Marks `uuid` as most recently used (plan 7.2).
    fn record_access(&mut self, uuid: Uuid) {
        if let Some(pos) = self.access_order.iter().position(|u| *u == uuid) {
            self.access_order.remove(pos);
        }
        self.access_order.push_back(uuid);
    }

    /// Evicts least-recently-used profiles until the cache fits the cap.
    fn evict_overflow(&mut self) {
        while self.profiles.len() > MAX_CACHED_PROFILES {
            // Pop from the front; skip stale ids already gone from the map
            // (tests may insert into `profiles` directly, bypassing
            // `record_access`, so fall back to any key to guarantee progress).
            let victim = self
                .access_order
                .pop_front()
                .filter(|uuid| self.profiles.contains_key(uuid))
                .or_else(|| self.access_order.pop_front())
                .or_else(|| self.profiles.keys().next().copied());
            match victim {
                Some(uuid) => {
                    self.profiles.remove(&uuid);
                }
                None => break,
            }
        }
    }

    /// Returns the pending snapshot when the in-memory state is newer than the last write.
    fn next_snapshot(&mut self) -> Option<(u64, Vec<CachedProfile>)> {
        if self.attempted_generation == self.generation {
            return None;
        }
        let entries = self.profiles.values().cloned().collect();
        Some((self.generation, entries))
    }
}

/// State shared between the cache handle and its background writer.
struct Shared {
    path: PathBuf,
    state: Mutex<CacheState>,
    wake: Condvar,
}

/// Disk-backed profiles keyed by the authenticated UUID.
///
/// Cache entries can restore signed skin properties after a verified forwarding request omits
/// them. They are deliberately never sufficient to authenticate a connection by themselves.
///
/// Updates are applied to the in-memory map immediately and persisted by a single background
/// writer that coalesces bursts, so [`ProfileCache::resolve_verified`] never blocks on disk
/// I/O. Call [`ProfileCache::flush`] when the file must be current for another reader; dropping
/// the cache flushes it as well.
pub struct ProfileCache {
    shared: Arc<Shared>,
    writer: Option<JoinHandle<()>>,
}

impl ProfileCache {
    /// Loads `<directory>/profile_cache.json`, tolerating a missing or malformed cache file.
    #[must_use]
    pub fn load_from_dir(directory: &Path) -> Self {
        let path = directory.join("profile_cache.json");
        let profiles = std::fs::metadata(&path)
            .ok()
            .filter(|metadata| metadata.len() <= MAX_PROFILE_CACHE_FILE_BYTES)
            .and_then(|_| std::fs::read(&path).ok())
            .and_then(|bytes| serde_json::from_slice::<CacheFile>(&bytes).ok())
            .filter(|cache| cache.schema == CACHE_SCHEMA)
            .map(|cache| cache.profiles)
            .unwrap_or_default();
        let access_order: VecDeque<Uuid> = profiles.iter().map(|profile| profile.uuid).collect();
        let profiles: HashMap<Uuid, CachedProfile> =
            profiles.into_iter().map(|p| (p.uuid, p)).collect();
        let shared = Arc::new(Shared {
            path,
            state: Mutex::new({
                let mut state = CacheState {
                    profiles,
                    access_order,
                    ..CacheState::default()
                };
                state.evict_overflow();
                state
            }),
            wake: Condvar::new(),
        });
        let writer = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("rad-profile-cache-writer".to_owned())
                .spawn(move || writer_loop(&shared))
                .ok()
        };
        Self { shared, writer }
    }

    /// Stores authenticated properties, or restores signed textures for the same verified UUID.
    /// Empty property lists never overwrite a cached profile.
    ///
    /// Stored properties become visible to later calls on this cache immediately. The returned
    /// result only reports whether the update was queued; persistence errors are reported by
    /// [`ProfileCache::flush`].
    pub fn resolve_verified(
        &self,
        uuid: Uuid,
        username: &str,
        properties: Vec<GameProfileProperty>,
    ) -> (Vec<GameProfileProperty>, io::Result<()>) {
        let mut state = lock_state(&self.shared);

        if !properties.is_empty() {
            state.profiles.insert(
                uuid,
                CachedProfile {
                    uuid,
                    username: username.to_owned(),
                    properties: properties.clone(),
                    cached_at: unix_timestamp(),
                },
            );
            state.record_access(uuid);
            state.evict_overflow();
            state.generation += 1;
            if self.writer.is_some() {
                self.shared.wake.notify_one();
                return (properties, Ok(()));
            }
            // The writer thread could not be started: keep the old synchronous behaviour.
            let generation = state.generation;
            let snapshot: Vec<_> = state.profiles.values().cloned().collect();
            drop(state);
            let result = write_snapshot(&self.shared.path, &snapshot);
            let mut state = lock_state(&self.shared);
            state.attempted_generation = generation;
            state.write_count += 1;
            match &result {
                Ok(()) => state.last_error = None,
                Err(error) => state.last_error = Some(error.to_string()),
            }
            return (properties, result);
        }

        let hit = state
            .profiles
            .get(&uuid)
            .is_some_and(|profile| profile.username.eq_ignore_ascii_case(username));
        if hit {
            state.record_access(uuid);
        }
        let recovered = state
            .profiles
            .get(&uuid)
            .filter(|profile| profile.username.eq_ignore_ascii_case(username))
            .map(|profile| {
                profile
                    .properties
                    .iter()
                    .filter(|property| {
                        property.name == "textures"
                            && property.signature.as_ref().is_some_and(|s| !s.is_empty())
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        (recovered, Ok(()))
    }

    /// Waits until every queued update has been written to disk and returns the most recent
    /// write error, if any.
    ///
    /// Intended for tests, shutdown, and cases where another [`ProfileCache`] instance is about
    /// to read the same file. It is a no-op when nothing is pending, and repeated calls without
    /// new updates do not write again.
    pub fn flush(&self) -> io::Result<()> {
        let mut state = lock_state(&self.shared);
        let target = state.generation;
        self.shared.wake.notify_all();
        while state.attempted_generation < target {
            if self.writer.as_ref().is_none_or(JoinHandle::is_finished) {
                return Err(io::Error::other(
                    "profile cache writer stopped before flushing",
                ));
            }
            state = wait_state(&self.shared, state);
        }
        match state.last_error.as_deref() {
            Some(error) => Err(io::Error::other(error.to_owned())),
            None => Ok(()),
        }
    }

    /// Number of snapshot writes performed, used by tests to observe coalescing.
    #[cfg(test)]
    fn write_count(&self) -> usize {
        lock_state(&self.shared).write_count
    }
}

impl Drop for ProfileCache {
    fn drop(&mut self) {
        let _ = self.flush();
        lock_state(&self.shared).shutdown = true;
        self.shared.wake.notify_all();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// Background writer: persists the newest snapshot and coalesces every update that arrives
/// while a write is in flight into the following write.
fn writer_loop(shared: &Shared) {
    loop {
        let (generation, snapshot) = {
            let mut state = lock_state(shared);
            loop {
                if let Some(pending) = state.next_snapshot() {
                    break pending;
                }
                if state.shutdown {
                    return;
                }
                state = wait_state(shared, state);
            }
        };

        let result = write_snapshot(&shared.path, &snapshot);

        let mut state = lock_state(shared);
        state.attempted_generation = generation;
        state.write_count += 1;
        match result {
            Ok(()) => state.last_error = None,
            Err(error) => state.last_error = Some(error.to_string()),
        }
        shared.wake.notify_all();
    }
}

/// Serializes `profiles` and atomically replaces the cache file with them.
///
/// The on-disk layout is unchanged: a schema-1 [`CacheFile`] with entries sorted by UUID.
fn write_snapshot(path: &Path, profiles: &[CachedProfile]) -> io::Result<()> {
    let mut entries = profiles.to_vec();
    entries.sort_by_key(|profile| profile.uuid);
    let bytes = serde_json::to_vec_pretty(&CacheFile {
        schema: CACHE_SCHEMA,
        profiles: entries,
    })
    .map_err(io::Error::other)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let write_id = NEXT_WRITE_ID.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{write_id}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    // `rename` replaces an existing destination atomically on Unix, but fails when the
    // destination exists on Windows. Move the old cache aside first, then restore it if
    // installing the new file fails so repeated logins keep refreshing the durable cache.
    let backup = path.with_extension(format!("json.{}.{write_id}.bak", std::process::id()));
    let had_previous = path.exists();
    if had_previous {
        if backup.exists() {
            std::fs::remove_file(&backup)?;
        }
        std::fs::rename(path, &backup)?;
    }
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        if had_previous {
            let _ = std::fs::rename(&backup, path);
        }
        return Err(error);
    }
    if had_previous {
        std::fs::remove_file(backup)?;
    }
    Ok(())
}

/// Locks the shared state, recovering the data if a thread panicked mid-update.
fn lock_state(shared: &Shared) -> MutexGuard<'_, CacheState> {
    shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Waits for a wake-up while releasing the state lock.
fn wait_state<'a>(
    shared: &'a Shared,
    state: MutexGuard<'a, CacheState>,
) -> MutexGuard<'a, CacheState> {
    shared
        .wake
        .wait(state)
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rad-profile-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn signed_texture(value: &str) -> GameProfileProperty {
        GameProfileProperty {
            name: "textures".into(),
            value: value.into(),
            signature: Some(format!("signature-{value}")),
        }
    }

    #[test]
    fn only_verified_uuid_can_recover_signed_textures_after_restart() {
        let dir = temp_dir("restart");
        let uuid = Uuid::from_u128(0x1234);
        let texture = signed_texture("signed-value");
        let cache = ProfileCache::load_from_dir(&dir);
        let (stored, result) = cache.resolve_verified(uuid, "Player", vec![texture.clone()]);
        assert_eq!(stored, vec![texture.clone()]);
        assert!(result.is_ok());
        cache.flush().expect("flush first profile");

        let reloaded = ProfileCache::load_from_dir(&dir);
        let (recovered, result) = reloaded.resolve_verified(uuid, "player", Vec::new());
        assert!(result.is_ok());
        assert_eq!(recovered, vec![texture.clone()]);
        let (wrong_user, _) =
            reloaded.resolve_verified(Uuid::from_u128(0x5678), "Player", Vec::new());
        assert!(wrong_user.is_empty());
        let second = signed_texture("second-value");
        let (_, result) =
            reloaded.resolve_verified(Uuid::from_u128(0x5678), "OtherPlayer", vec![second.clone()]);
        assert!(result.is_ok());
        reloaded.flush().expect("flush second profile");
        let reloaded_again = ProfileCache::load_from_dir(&dir);
        assert_eq!(
            reloaded_again
                .resolve_verified(uuid, "Player", Vec::new())
                .0,
            vec![texture]
        );
        assert_eq!(
            reloaded_again
                .resolve_verified(Uuid::from_u128(0x5678), "OtherPlayer", Vec::new())
                .0,
            vec![second]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn inserted_profiles_are_visible_in_memory_before_flush() {
        let dir = temp_dir("memory");
        let cache = ProfileCache::load_from_dir(&dir);
        let uuid = Uuid::from_u128(0x99);
        let stored = signed_texture("memory-value");
        let (returned, result) = cache.resolve_verified(uuid, "MemoryPlayer", vec![stored.clone()]);
        assert!(result.is_ok());
        assert_eq!(returned, vec![stored.clone()]);

        let (recovered, _) = cache.resolve_verified(uuid, "memoryplayer", Vec::new());
        assert_eq!(recovered, vec![stored]);

        cache.flush().expect("flush profile");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pending_snapshots_collapse_to_the_newest_generation() {
        let mut state = CacheState::default();
        for id in 1..=64u128 {
            let uuid = Uuid::from_u128(id);
            state.profiles.insert(
                uuid,
                CachedProfile {
                    uuid,
                    username: format!("Player{id}"),
                    properties: vec![signed_texture(&format!("value{id}"))],
                    cached_at: 0,
                },
            );
            state.generation += 1;
        }
        let (generation, entries) = state.next_snapshot().expect("pending snapshot");
        assert_eq!(generation, 64);
        assert_eq!(entries.len(), 64);
        state.attempted_generation = generation;
        assert!(state.next_snapshot().is_none());
    }

    #[test]
    fn burst_of_inserts_results_in_a_single_disk_write() {
        let dir = temp_dir("burst");
        let cache = ProfileCache::load_from_dir(&dir);
        {
            // Hold the state lock across the burst so the writer cannot observe intermediate
            // generations; this is exactly the coalescing window seen under login bursts.
            let mut state = lock_state(&cache.shared);
            for id in 1..=64u128 {
                let uuid = Uuid::from_u128(id);
                state.profiles.insert(
                    uuid,
                    CachedProfile {
                        uuid,
                        username: format!("Burst{id}"),
                        properties: vec![signed_texture(&format!("value{id}"))],
                        cached_at: 0,
                    },
                );
                state.generation += 1;
            }
            cache.shared.wake.notify_all();
        }
        cache.flush().expect("flush burst");
        assert_eq!(
            cache.write_count(),
            1,
            "a burst must collapse into a single snapshot write"
        );

        let reloaded = ProfileCache::load_from_dir(&dir);
        for id in 1..=64u128 {
            let (recovered, _) =
                reloaded.resolve_verified(Uuid::from_u128(id), &format!("Burst{id}"), Vec::new());
            assert_eq!(recovered, vec![signed_texture(&format!("value{id}"))]);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_inserts_produce_a_consistent_file() {
        const THREADS: u128 = 8;
        const PER_THREAD: u128 = 8;
        let dir = temp_dir("concurrent");
        let cache = Arc::new(ProfileCache::load_from_dir(&dir));
        let mut workers = Vec::new();
        for thread_index in 0..THREADS {
            let cache = Arc::clone(&cache);
            workers.push(std::thread::spawn(move || {
                for item in 0..PER_THREAD {
                    let id = thread_index * PER_THREAD + item + 1;
                    let uuid = Uuid::from_u128(id);
                    let username = format!("Player{id}");
                    let (stored, result) = cache.resolve_verified(
                        uuid,
                        &username,
                        vec![signed_texture(&format!("value{id}"))],
                    );
                    assert!(result.is_ok());
                    assert_eq!(stored.len(), 1);
                }
            }));
        }
        for worker in workers {
            worker.join().expect("worker thread");
        }
        cache.flush().expect("flush concurrent inserts");

        let reloaded = ProfileCache::load_from_dir(&dir);
        for id in 1..=THREADS * PER_THREAD {
            let (recovered, _) =
                reloaded.resolve_verified(Uuid::from_u128(id), &format!("Player{id}"), Vec::new());
            assert_eq!(recovered, vec![signed_texture(&format!("value{id}"))]);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn flush_is_deterministic_and_does_not_rewrite() {
        let dir = temp_dir("flush");
        let cache = ProfileCache::load_from_dir(&dir);
        let uuid = Uuid::from_u128(0x77);
        let texture = signed_texture("flush-value");
        let (_, result) = cache.resolve_verified(uuid, "FlushPlayer", vec![texture.clone()]);
        assert!(result.is_ok());

        cache.flush().expect("first flush");
        let writes = cache.write_count();
        let first = std::fs::read(dir.join("profile_cache.json")).expect("cache file");

        cache.flush().expect("second flush");
        assert_eq!(cache.write_count(), writes, "an idle flush must not write");
        let second = std::fs::read(dir.join("profile_cache.json")).expect("cache file");
        assert_eq!(first, second);

        let reloaded = ProfileCache::load_from_dir(&dir);
        assert_eq!(
            reloaded.resolve_verified(uuid, "FlushPlayer", Vec::new()).0,
            vec![texture]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn write_errors_are_reported_by_flush() {
        let dir = temp_dir("errors");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not a directory").expect("write blocker file");
        let cache = ProfileCache::load_from_dir(&blocker);
        let stored = signed_texture("error-value");
        let (properties, queued) =
            cache.resolve_verified(Uuid::from_u128(1), "ErrorPlayer", vec![stored.clone()]);
        assert_eq!(properties, vec![stored]);
        assert!(queued.is_ok(), "queueing must succeed on the login path");
        assert!(
            cache.flush().is_err(),
            "the write failure must surface on flush"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn oversize_cache_file_is_treated_as_empty() {
        let dir = temp_dir("oversize");
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let uuid = Uuid::from_u128(0xabc);
        let texture = signed_texture("oversize-value");
        // Write a valid cache, then stretch it past the cap (sparse), so the
        // size check — not JSON parsing — is what rejects it.
        let cache = ProfileCache::load_from_dir(&dir);
        cache
            .resolve_verified(uuid, "BigPlayer", vec![texture])
            .1
            .expect("queue profile");
        cache.flush().expect("flush profile");
        drop(cache);
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join("profile_cache.json"))
            .expect("open cache file")
            .set_len(MAX_PROFILE_CACHE_FILE_BYTES + 1)
            .expect("stretch cache file");

        let reloaded = ProfileCache::load_from_dir(&dir);
        let (recovered, result) = reloaded.resolve_verified(uuid, "BigPlayer", Vec::new());
        assert!(result.is_ok());
        assert!(
            recovered.is_empty(),
            "oversize cache files must be ignored like corrupt ones"
        );
        drop(reloaded);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lru_cap_evicts_least_recently_used_profile() {
        let mut state = CacheState::default();
        for id in 1..=(MAX_CACHED_PROFILES as u128 + 1) {
            let uuid = Uuid::from_u128(id);
            state.profiles.insert(
                uuid,
                CachedProfile {
                    uuid,
                    username: format!("Player{id}"),
                    properties: vec![signed_texture(&format!("value{id}"))],
                    cached_at: 0,
                },
            );
            state.record_access(uuid);
            state.evict_overflow();
        }
        assert_eq!(state.profiles.len(), MAX_CACHED_PROFILES);
        // Oldest insert evicted; newest retained.
        assert!(!state.profiles.contains_key(&Uuid::from_u128(1)));
        assert!(
            state
                .profiles
                .contains_key(&Uuid::from_u128(MAX_CACHED_PROFILES as u128 + 1))
        );
        // A read touch protects the next-oldest from the following eviction.
        let protected = Uuid::from_u128(2);
        state.record_access(protected);
        let extra = Uuid::from_u128(99_999);
        state.profiles.insert(
            extra,
            CachedProfile {
                uuid: extra,
                username: "Extra".into(),
                properties: vec![signed_texture("extra")],
                cached_at: 0,
            },
        );
        state.record_access(extra);
        state.evict_overflow();
        assert_eq!(state.profiles.len(), MAX_CACHED_PROFILES);
        assert!(state.profiles.contains_key(&protected));
        assert!(!state.profiles.contains_key(&Uuid::from_u128(3)));
    }
}
