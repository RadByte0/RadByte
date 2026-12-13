//! Priority streaming queues and parallel chunk generation helpers.
//!
//! The former `AsyncChunkPipeline`, `AsyncSaveQueue`, and `TickProfiler`
//! types were removed (plan 9.6): they had no production callers — the
//! streamer in `net::play_helpers` and the autosave in `net` drove
//! generation/saving directly, and the save queue had no result/error
//! channel, so it could not be wired honestly.

use std::sync::Arc;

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
}
