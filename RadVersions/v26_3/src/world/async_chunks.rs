//! Bounded background chunk generation pipeline and priority streaming queues.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};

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
