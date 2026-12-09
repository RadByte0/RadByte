//! Bounded background chunk generation pipeline and priority streaming queues.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};

use rayon::prelude::*;

/// Returns all chunk coordinates within `view_distance` of `center`, sorted nearest-first.
#[must_use]
pub fn prioritized_chunk_queue(center: (i32, i32), view_distance: i32) -> Vec<(i32, i32)> {
    let vd = view_distance.max(0);
    let mut coords = Vec::with_capacity(((vd * 2 + 1) * (vd * 2 + 1)) as usize);
    for dx in -vd..=vd {
        for dz in -vd..=vd {
            coords.push((center.0 + dx, center.1 + dz));
        }
    }
    coords.sort_by_key(|&(x, z)| {
        let rx = i64::from(x - center.0);
        let rz = i64::from(z - center.1);
        (rx * rx + rz * rz, rx.abs().max(rz.abs()), x, z)
    });
    coords
}

/// Number of chunks generated per streaming wave when a player syncs chunk data.
pub const CHUNK_STREAM_WAVE_SIZE: usize = 32;

/// Splits a nearest-first chunk queue into contiguous generation waves.
///
/// Each returned slice preserves the queue's priority order and every input
/// coordinate appears in exactly one wave. `wave_size` is clamped to at least
/// one so a zero size still makes progress.
pub fn chunk_waves(coords: &[(i32, i32)], wave_size: usize) -> std::slice::Chunks<'_, (i32, i32)> {
    coords.chunks(wave_size.max(1))
}

/// Returns loaded chunk coordinates that fall outside `view_distance` of `center`.
#[must_use]
pub fn chunks_to_unload(
    center: (i32, i32),
    view_distance: i32,
    loaded: &[(i32, i32)],
) -> Vec<(i32, i32)> {
    let vd = view_distance.max(0);
    loaded
        .iter()
        .copied()
        .filter(|&(x, z)| (x - center.0).abs() > vd || (z - center.1).abs() > vd)
        .collect()
}

/// Bounded background worker pool for asynchronous chunk generation.
#[allow(clippy::type_complexity)]
pub struct AsyncChunkPipeline<T: Send + 'static> {
    queue: Arc<(Mutex<VecDeque<(i32, i32)>>, Condvar)>,
    results: Arc<Mutex<Vec<((i32, i32), T)>>>,
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl<T: Send + 'static> AsyncChunkPipeline<T> {
    /// Spawns `worker_count` background threads running `generator(chunk_x, chunk_z)`.
    pub fn new<F>(worker_count: usize, generator: F) -> Self
    where
        F: Fn(i32, i32) -> T + Send + Sync + 'static,
    {
        let queue = Arc::new((Mutex::new(VecDeque::new()), Condvar::new()));
        let results = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gen_fn = Arc::new(generator);

        let count = worker_count.max(1);
        let mut workers = Vec::with_capacity(count);
        for idx in 0..count {
            let q = Arc::clone(&queue);
            let res = Arc::clone(&results);
            let stop = Arc::clone(&shutdown);
            let g = Arc::clone(&gen_fn);
            let handle = std::thread::Builder::new()
                .name(format!("rad-chunk-gen-{idx}"))
                .spawn(move || {
                    loop {
                        let coord = {
                            let (lock, cvar) = &*q;
                            let mut guard = lock
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            while guard.is_empty()
                                && !stop.load(std::sync::atomic::Ordering::Relaxed)
                            {
                                guard = cvar
                                    .wait(guard)
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                            }
                            if stop.load(std::sync::atomic::Ordering::Relaxed) && guard.is_empty() {
                                return;
                            }
                            guard.pop_front()
                        };
                        if let Some((cx, cz)) = coord {
                            let built = g(cx, cz);
                            res.lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(((cx, cz), built));
                        }
                    }
                })
                .expect("failed to spawn chunk worker");
            workers.push(handle);
        }

        Self {
            queue,
            results,
            shutdown,
            workers,
        }
    }

    /// Enqueues a chunk coordinate for background generation.
    pub fn enqueue(&self, chunk_x: i32, chunk_z: i32) {
        let (lock, cvar) = &*self.queue;
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back((chunk_x, chunk_z));
        cvar.notify_one();
    }

    /// Drains all completed chunks produced by the background workers.
    pub fn drain_ready(&self) -> Vec<((i32, i32), T)> {
        let mut guard = self
            .results
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }
}

impl<T: Send + 'static> Drop for AsyncChunkPipeline<T> {
    fn drop(&mut self) {
        self.shutdown
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.queue.1.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

/// Generates multiple chunks in parallel using rayon's thread pool.
/// Returns results in the same order as the input coordinates.
#[must_use]
pub fn generate_chunk_batch_parallel<T>(
    chunk_coords: Vec<(i32, i32)>,
    generator: impl Fn(i32, i32) -> T + Send + Sync + 'static,
) -> Vec<T>
where
    T: Send,
{
    let gen_fn = Arc::new(generator);
    chunk_coords
        .into_par_iter()
        .map(|(cx, cz)| {
            let g = Arc::clone(&gen_fn);
            g(cx, cz)
        })
        .collect()
}

/// Parallel chunk batch generation with progress tracking.
/// Splits a large chunk generation task into sized batches for better work-stealing.
#[must_use]
pub fn generate_chunk_batch_parallel_sized<T>(
    chunk_coords: Vec<(i32, i32)>,
    generator: impl Fn(i32, i32) -> T + Send + Sync + 'static,
    batch_size: usize,
) -> Vec<T>
where
    T: Send,
{
    if batch_size == 0 || batch_size >= chunk_coords.len() {
        return generate_chunk_batch_parallel(chunk_coords, generator);
    }

    let gen_fn = Arc::new(generator);
    chunk_coords
        .into_par_iter()
        .chunks(batch_size)
        .flat_map(|chunk| {
            let g = Arc::clone(&gen_fn);
            chunk
                .into_par_iter()
                .map(move |(cx, cz)| g(cx, cz))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prioritized_chunk_queue_orders_nearest_first() {
        let q = prioritized_chunk_queue((10, -5), 2);
        assert_eq!(q.len(), 25);
        assert_eq!(q[0], (10, -5));
    }

    #[test]
    fn chunk_waves_partition_queue_in_priority_order() {
        let queue = prioritized_chunk_queue((10, -5), 3);
        let waves: Vec<Vec<(i32, i32)>> = chunk_waves(&queue, 7).map(<[_]>::to_vec).collect();
        assert_eq!(waves.len(), 7);
        assert!(waves.iter().all(|wave| wave.len() == 7));
        let flattened: Vec<(i32, i32)> = waves.into_iter().flatten().collect();
        assert_eq!(flattened, queue);
    }

    #[test]
    fn chunk_waves_handle_small_lists_and_boundaries() {
        assert_eq!(chunk_waves(&[], 8).count(), 0);

        let single = [(0, 0)];
        let waves: Vec<_> = chunk_waves(&single, 8).collect();
        assert_eq!(waves, vec![&single[..]]);

        let exact = [(0, 0), (1, 0), (0, 1), (1, 1)];
        let sizes: Vec<usize> = chunk_waves(&exact, 2).map(|wave| wave.len()).collect();
        assert_eq!(sizes, vec![2, 2]);

        let sizes: Vec<usize> = chunk_waves(&exact, 0).map(|wave| wave.len()).collect();
        assert_eq!(sizes, vec![1, 1, 1, 1]);
    }

    #[test]
    fn chunks_to_unload_detects_out_of_range_chunks() {
        let loaded = vec![(0, 0), (1, 1), (3, 0), (0, -4)];
        let unload = chunks_to_unload((0, 0), 2, &loaded);
        assert_eq!(unload, vec![(3, 0), (0, -4)]);
    }

    #[test]
    fn async_chunk_pipeline_generates_chunks_in_background() {
        let pipeline = AsyncChunkPipeline::new(2, |x, z| x * 100 + z);
        for (x, z) in prioritized_chunk_queue((0, 0), 1) {
            pipeline.enqueue(x, z);
        }
        let mut collected = Vec::new();
        let start = std::time::Instant::now();
        while collected.len() < 9 && start.elapsed() < std::time::Duration::from_secs(2) {
            collected.extend(pipeline.drain_ready());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(collected.len(), 9);
    }
}

/// Bounded background save queue for asynchronous region/chunk disk writes.
pub struct AsyncSaveQueue {
    tx: Option<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>>,
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl AsyncSaveQueue {
    /// Starts a dedicated background save worker thread.
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let flight = Arc::clone(&in_flight);
        let worker = std::thread::Builder::new()
            .name("rad-async-save".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                    flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                }
            })
            .ok();

        Self {
            tx: Some(tx),
            in_flight,
            worker,
        }
    }

    /// Enqueues a write task to run off the main 20 TPS tick thread.
    pub fn enqueue<F>(&self, task: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if let Some(tx) = &self.tx {
            self.in_flight
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if tx.send(Box::new(task)).is_err() {
                self.in_flight
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    /// Returns the number of queued or currently executing save tasks.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Blocks until all queued save tasks have completed.
    pub fn flush_all(&self) {
        while self.in_flight() > 0 {
            std::thread::yield_now();
        }
    }
}

impl Default for AsyncSaveQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AsyncSaveQueue {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Rolling-window 20 TPS tick duration profiler (mspt).
#[derive(Debug, Clone)]
pub struct TickProfiler {
    samples: VecDeque<f64>,
    capacity: usize,
}

impl TickProfiler {
    /// Creates a new profiler keeping up to `capacity` recent tick durations.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(capacity.max(1)),
            capacity: capacity.max(1),
        }
    }

    /// Records a single tick duration in milliseconds.
    pub fn record_ms(&mut self, ms: f64) {
        if self.samples.len() >= self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(ms.max(0.0));
    }

    /// Returns the rolling average milliseconds per tick.
    #[must_use]
    pub fn average_mspt(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum: f64 = self.samples.iter().sum();
        sum / (self.samples.len() as f64)
    }

    /// Returns the maximum recorded milliseconds per tick in the window.
    #[must_use]
    pub fn max_mspt(&self) -> f64 {
        self.samples.iter().copied().fold(0.0, f64::max)
    }

    /// Returns `true` when rolling average MSPT is strictly under the 50ms 20 TPS budget.
    #[must_use]
    pub fn within_20tps_budget(&self) -> bool {
        self.average_mspt() < 50.0
    }

    /// Formats a concise `tps` / `mspt` / `status` diagnostic line.
    #[must_use]
    pub fn format_tps_report(&self, players: usize, chunks: usize, entities: usize) -> String {
        let avg = self.average_mspt();
        let tps = if avg <= 0.0 {
            20.0
        } else {
            (1000.0 / avg).min(20.0)
        };
        format!(
            "TPS: {tps:.2} | MSPT avg={avg:.2}ms max={:.2}ms | players={players} | chunks={chunks} | entities={entities}",
            self.max_mspt()
        )
    }
}

#[cfg(test)]
mod phase15_tests {
    use super::*;

    #[test]
    fn async_save_queue_flushes_all_writes_on_shutdown() {
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let queue = AsyncSaveQueue::new();
        for _ in 0..8 {
            let c = Arc::clone(&counter);
            queue.enqueue(move || {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
        }
        queue.flush_all();
        assert_eq!(queue.in_flight(), 0);
        assert_eq!(counter.load(std::sync::atomic::Ordering::SeqCst), 8);
    }

    #[test]
    fn tick_profiler_tracks_rolling_mspt_under_50ms() {
        let mut profiler = TickProfiler::new(100);
        for i in 0..20 {
            profiler.record_ms(1.0 + (i as f64) * 0.1);
        }
        assert!(profiler.within_20tps_budget());
        assert!(profiler.average_mspt() < 5.0);
        assert!(profiler.max_mspt() >= 2.9);
        let report = profiler.format_tps_report(3, 120, 45);
        assert!(report.contains("TPS: 20.00"));
        assert!(report.contains("players=3"));
    }
}

/// Returns `true` if `entity_pos` is within `view_distance_chunks` (Chebyshev) of `player_pos`.
#[must_use]
pub fn is_within_view_distance(
    player_pos: (f64, f64),
    entity_pos: (f64, f64),
    view_distance_chunks: i32,
) -> bool {
    let pcx = (player_pos.0.floor() as i32) >> 4;
    let pcz = (player_pos.1.floor() as i32) >> 4;
    let ecx = (entity_pos.0.floor() as i32) >> 4;
    let ecz = (entity_pos.1.floor() as i32) >> 4;
    let vd = view_distance_chunks.max(0);
    (pcx - ecx).abs() <= vd && (pcz - ecz).abs() <= vd
}
