//! Parallel 4-color checkerboard region tick partitioning for 20 TPS world ticks.

use std::collections::BTreeMap;

/// Partitions `chunks` into 4 checkerboard phases of non-adjacent `region_size x region_size` regions.
#[must_use]
#[allow(clippy::type_complexity)]
pub fn partition_non_adjacent_regions(
    chunks: &[(i32, i32)],
    region_size: i32,
) -> [Vec<Vec<(i32, i32)>>; 4] {
    let size = region_size.max(1);
    let mut buckets: [BTreeMap<(i32, i32), Vec<(i32, i32)>>; 4] = Default::default();
    for &(cx, cz) in chunks {
        let rx = cx.div_euclid(size);
        let rz = cz.div_euclid(size);
        let color = ((rx.rem_euclid(2) << 1) | rz.rem_euclid(2)) as usize;
        buckets[color].entry((rx, rz)).or_default().push((cx, cz));
    }
    buckets.map(|b| b.into_values().collect())
}

/// Ticks all `chunks` in 4 deterministic phases, running non-adjacent regions in parallel.
pub fn tick_regions_parallel<F>(chunks: &[(i32, i32)], region_size: i32, tick_fn: F)
where
    F: Fn(&[(i32, i32)]) + Sync,
{
    let phases = partition_non_adjacent_regions(chunks, region_size);
    for phase in phases {
        if phase.is_empty() {
            continue;
        }
        std::thread::scope(|s| {
            for region in &phase {
                let f = &tick_fn;
                s.spawn(move || f(region));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn parallel_region_tick_processes_all_256_chunks_without_overlap() {
        let mut chunks = Vec::new();
        for x in -8..8 {
            for z in -8..8 {
                chunks.push((x, z));
            }
        }
        let ticked = AtomicUsize::new(0);
        tick_regions_parallel(&chunks, 4, |region| {
            ticked.fetch_add(region.len(), Ordering::Relaxed);
        });
        assert_eq!(ticked.load(Ordering::Relaxed), 256);
    }
}
