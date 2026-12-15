//! Differential Oracle for comparing RadByte-generated chunks against Vanilla `.mca` fixtures.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use super::{VanillaBlockPalette, VanillaOverworldGenerator};
use crate::world_core::anvil::{
    AnvilDecodeError, AnvilRegion, BIOME_CELLS, ChunkColumn, MIN_WORLD_Y,
};
use crate::world_core::worldgen::{OVERWORLD_SECTIONS, WorldgenPalette, WorldgenRegistry};

const WORLD_HEIGHT: i32 = (OVERWORLD_SECTIONS as i32) * 16;
const MAX_WORLD_Y_EXCLUSIVE: i32 = MIN_WORLD_Y + WORLD_HEIGHT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VoxelClass {
    Air,
    Fluid,
    Solid,
}

fn classify_voxel(state: u16, regs: &dyn WorldgenRegistry) -> VoxelClass {
    if regs.is_air_state(state) {
        VoxelClass::Air
    } else if regs.is_fluid_state(state) {
        VoxelClass::Fluid
    } else {
        VoxelClass::Solid
    }
}

fn pct(matched: usize, total: usize) -> f64 {
    if total == 0 {
        100.0
    } else {
        (matched as f64) * 100.0 / (total as f64)
    }
}

fn resolve_block_name(state: u16, regs: &dyn WorldgenRegistry) -> String {
    regs.block_by_state(state)
        .map_or_else(|| format!("state:{state}"), |b| b.name)
}

fn top_mismatches_from_counts(
    counts: &HashMap<(u16, u16), usize>,
    regs: &dyn WorldgenRegistry,
) -> Vec<BlockMismatchSummary> {
    let mut entries: Vec<((u16, u16), usize)> =
        counts.iter().map(|(&pair, &count)| (pair, count)).collect();
    entries.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    entries.truncate(5);
    entries
        .into_iter()
        .map(|((exp, act), count)| BlockMismatchSummary {
            expected_block: resolve_block_name(exp, regs),
            actual_block: resolve_block_name(act, regs),
            count,
        })
        .collect()
}

/// Summary of the most frequent `(expected, actual)` block state mismatches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockMismatchSummary {
    /// Expected Vanilla block identifier (or `state:<id>` fallback).
    pub expected_block: String,
    /// Actual RadByte block identifier (or `state:<id>` fallback).
    pub actual_block: String,
    /// Number of voxels with this mismatch.
    pub count: usize,
}

/// Parity metrics between an expected Vanilla [`ChunkColumn`] and an actual RadByte [`ChunkColumn`].
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkDiffReport {
    /// Number of `4x4x4` biome cells whose IDs match exactly.
    pub biome_cells_matched: usize,
    /// Total `4x4x4` biome cells compared.
    pub biome_cells_total: usize,
    /// Number of `(x, z)` surface columns compared.
    pub surface_columns_compared: usize,
    /// Mean absolute error of top non-air Y height across compared columns.
    pub height_mae: f64,
    /// Signed mean of (`actual` top Y - `expected` top Y) across compared
    /// columns; positive means RadByte terrain sits above Vanilla.
    pub height_bias_mean: f64,
    /// Signed median of (`actual` top Y - `expected` top Y) across columns.
    pub height_bias_median: i32,
    /// Maximum absolute difference in top non-air Y height across compared columns.
    pub height_max_diff: i32,
    /// Number of voxels with matching `VoxelClass` (`Air`, `Fluid`, `Solid`).
    pub solid_voxels_matched: usize,
    /// Number of voxels with identical numeric block state IDs.
    pub exact_blocks_matched: usize,
    /// Total number of voxels compared.
    pub total_voxels: usize,
    /// Top 5 most frequent block mismatches sorted descending by count.
    pub top_mismatches: Vec<BlockMismatchSummary>,
}

impl ChunkDiffReport {
    /// Percentage of `4x4x4` biome cells that match exactly.
    #[must_use]
    pub fn biome_match_pct(&self) -> f64 {
        pct(self.biome_cells_matched, self.biome_cells_total)
    }

    /// Percentage of voxels matching in coarse class (`Air` / `Fluid` / `Solid`).
    #[must_use]
    pub fn solid_match_pct(&self) -> f64 {
        pct(self.solid_voxels_matched, self.total_voxels)
    }

    /// Percentage of voxels with identical block state IDs.
    #[must_use]
    pub fn exact_block_match_pct(&self) -> f64 {
        pct(self.exact_blocks_matched, self.total_voxels)
    }

    /// Formats a concise human-readable parity summary.
    #[must_use]
    pub fn format_report(&self) -> String {
        let mut out = format!(
            "biomes={:.2}% ({}/{}), height_mae={:.2} (max_dy={}), height_bias={:.2} (median {}), solid={:.2}% ({}/{}), exact={:.2}% ({}/{})",
            self.biome_match_pct(),
            self.biome_cells_matched,
            self.biome_cells_total,
            self.height_mae,
            self.height_max_diff,
            self.height_bias_mean,
            self.height_bias_median,
            self.solid_match_pct(),
            self.solid_voxels_matched,
            self.total_voxels,
            self.exact_block_match_pct(),
            self.exact_blocks_matched,
            self.total_voxels,
        );
        if !self.top_mismatches.is_empty() {
            out.push_str("\ntop_mismatches:");
            for m in &self.top_mismatches {
                let _ = write!(
                    out,
                    "\n  - {} -> {}: {}",
                    m.expected_block, m.actual_block, m.count
                );
            }
        }
        out
    }
}

/// Aggregated parity report across a list of chunks in a Vanilla `.mca` world directory.
#[derive(Debug, Clone, PartialEq)]
pub struct RegionDiffReport {
    /// Number of requested chunks found and compared.
    pub chunks_compared: usize,
    /// Number of requested chunks absent from the region files.
    pub chunks_missing: usize,
    /// Aggregated metrics across all compared chunks.
    pub aggregate: ChunkDiffReport,
}

impl RegionDiffReport {
    /// Formats a concise human-readable summary for the region comparison.
    #[must_use]
    pub fn format_report(&self) -> String {
        format!(
            "chunks_compared={}, chunks_missing={}\n{}",
            self.chunks_compared,
            self.chunks_missing,
            self.aggregate.format_report()
        )
    }
}

fn median_i32(values: &mut [i32]) -> i32 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    values[values.len() / 2]
}

fn compare_chunks_with_counts(
    expected: &ChunkColumn,
    actual: &ChunkColumn,
    regs: &dyn WorldgenRegistry,
    mismatch_counts: &mut HashMap<(u16, u16), usize>,
    total_abs_dy: &mut u64,
    all_signed_dy: &mut Vec<i32>,
) -> ChunkDiffReport {
    let mut height_max_diff = 0_i32;
    let mut solid_voxels_matched = 0_usize;
    let mut exact_blocks_matched = 0_usize;
    let mut total_voxels = 0_usize;
    let mut column_abs_dy_sum = 0_u64;
    let mut column_signed_dy_sum = 0_i64;
    let mut signed_dys: Vec<i32> = Vec::with_capacity(256);

    for lx in 0..16 {
        for lz in 0..16 {
            let mut exp_top = MIN_WORLD_Y - 1;
            let mut act_top = MIN_WORLD_Y - 1;

            for wy in MIN_WORLD_Y..MAX_WORLD_Y_EXCLUSIVE {
                let exp = expected.get_block(lx, wy, lz);
                let act = actual.get_block(lx, wy, lz);
                let exp_class = classify_voxel(exp, regs);
                let act_class = classify_voxel(act, regs);

                if exp_class != VoxelClass::Air {
                    exp_top = wy;
                }
                if act_class != VoxelClass::Air {
                    act_top = wy;
                }
                if exp_class == act_class {
                    solid_voxels_matched += 1;
                }
                if exp == act {
                    exact_blocks_matched += 1;
                } else {
                    *mismatch_counts.entry((exp, act)).or_insert(0) += 1;
                }
                total_voxels += 1;
            }

            let signed_dy = act_top - exp_top;
            signed_dys.push(signed_dy);
            all_signed_dy.push(signed_dy);
            column_signed_dy_sum += i64::from(signed_dy);
            let dy = signed_dy.abs();
            if dy > height_max_diff {
                height_max_diff = dy;
            }
            column_abs_dy_sum += u64::try_from(dy).unwrap_or(0);
        }
    }

    *total_abs_dy += column_abs_dy_sum;

    let mut biome_cells_matched = 0_usize;
    let biome_cells_total = OVERWORLD_SECTIONS * BIOME_CELLS;
    for sec in 0..OVERWORLD_SECTIONS {
        let base_y = MIN_WORLD_Y + (sec as i32) * 16;
        for by in 0..4 {
            let wy = base_y + by * 4;
            for bz in 0..4 {
                for bx in 0..4 {
                    if expected.get_biome(bx * 4, wy, bz * 4)
                        == actual.get_biome(bx * 4, wy, bz * 4)
                    {
                        biome_cells_matched += 1;
                    }
                }
            }
        }
    }

    let surface_columns_compared = 256_usize;
    let mut sorted_signed = signed_dys;
    ChunkDiffReport {
        biome_cells_matched,
        biome_cells_total,
        surface_columns_compared,
        height_mae: (column_abs_dy_sum as f64) / (surface_columns_compared as f64),
        height_bias_mean: (column_signed_dy_sum as f64) / (surface_columns_compared as f64),
        height_bias_median: median_i32(&mut sorted_signed),
        height_max_diff,
        solid_voxels_matched,
        exact_blocks_matched,
        total_voxels,
        top_mismatches: top_mismatches_from_counts(mismatch_counts, regs),
    }
}

/// Compares `expected` (Vanilla reference) against `actual` (RadByte output) across
/// `4x4x4` biome cells, column surface heights, coarse voxel classes, and exact block states.
#[must_use]
pub fn compare_chunks(
    expected: &ChunkColumn,
    actual: &ChunkColumn,
    regs: &dyn WorldgenRegistry,
) -> ChunkDiffReport {
    let mut mismatch_counts = HashMap::new();
    let mut total_abs_dy = 0_u64;
    let mut all_signed_dy = Vec::new();
    compare_chunks_with_counts(
        expected,
        actual,
        regs,
        &mut mismatch_counts,
        &mut total_abs_dy,
        &mut all_signed_dy,
    )
}

/// Compares Vanilla `.mca` chunks in `world_dir` against [`VanillaOverworldGenerator`]
/// initialized with `seed` for every `(cx, cz)` coordinate in `chunks`.
pub fn compare_vanilla_region_dir(
    world_dir: &Path,
    seed: i64,
    chunks: &[(i32, i32)],
    regs: &dyn WorldgenRegistry,
) -> Result<RegionDiffReport, AnvilDecodeError> {
    let generator = VanillaOverworldGenerator::new(seed);
    compare_vanilla_region_dir_with_generator(world_dir, &generator, chunks, regs)
}

/// Compares Vanilla `.mca` chunks in `world_dir` against a preconfigured `generator`
/// (e.g. one built from the real datapack with
/// [`VanillaOverworldGenerator::from_datapack`]).
pub fn compare_vanilla_region_dir_with_generator(
    world_dir: &Path,
    generator: &VanillaOverworldGenerator,
    chunks: &[(i32, i32)],
    regs: &dyn WorldgenRegistry,
) -> Result<RegionDiffReport, AnvilDecodeError> {
    let wg_palette = WorldgenPalette::from_provider(regs.provider())
        .map_err(|_| AnvilDecodeError::ForeignOrCorrupt)?;
    let palette = VanillaBlockPalette::from_worldgen(&wg_palette);

    let mut chunks_compared = 0_usize;
    let mut chunks_missing = 0_usize;
    let mut biome_cells_matched = 0_usize;
    let mut biome_cells_total = 0_usize;
    let mut surface_columns_compared = 0_usize;
    let mut total_abs_dy = 0_u64;
    let mut height_max_diff = 0_i32;
    let mut solid_voxels_matched = 0_usize;
    let mut exact_blocks_matched = 0_usize;
    let mut total_voxels = 0_usize;
    let mut mismatch_counts = HashMap::new();
    let mut all_signed_dy: Vec<i32> = Vec::new();

    for &(cx, cz) in chunks {
        let Some(payload) = AnvilRegion::read_chunk_payload_checked(world_dir, cx, cz)? else {
            chunks_missing += 1;
            continue;
        };
        let expected = ChunkColumn::decode_storage_bytes_checked_with(&payload, regs.provider())?;
        let actual = generator.generate_chunk(cx, cz, &palette);

        let mut chunk_abs_dy = 0_u64;
        let report = compare_chunks_with_counts(
            &expected,
            &actual,
            regs,
            &mut mismatch_counts,
            &mut chunk_abs_dy,
            &mut all_signed_dy,
        );

        chunks_compared += 1;
        biome_cells_matched += report.biome_cells_matched;
        biome_cells_total += report.biome_cells_total;
        surface_columns_compared += report.surface_columns_compared;
        total_abs_dy += chunk_abs_dy;
        if report.height_max_diff > height_max_diff {
            height_max_diff = report.height_max_diff;
        }
        solid_voxels_matched += report.solid_voxels_matched;
        exact_blocks_matched += report.exact_blocks_matched;
        total_voxels += report.total_voxels;
    }

    let height_mae = if surface_columns_compared == 0 {
        0.0
    } else {
        (total_abs_dy as f64) / (surface_columns_compared as f64)
    };
    let height_bias_mean = if all_signed_dy.is_empty() {
        0.0
    } else {
        (all_signed_dy.iter().map(|&v| i64::from(v)).sum::<i64>() as f64)
            / (all_signed_dy.len() as f64)
    };
    let height_bias_median = median_i32(&mut all_signed_dy);

    Ok(RegionDiffReport {
        chunks_compared,
        chunks_missing,
        aggregate: ChunkDiffReport {
            biome_cells_matched,
            biome_cells_total,
            surface_columns_compared,
            height_mae,
            height_bias_mean,
            height_bias_median,
            height_max_diff,
            solid_voxels_matched,
            exact_blocks_matched,
            total_voxels,
            top_mismatches: top_mismatches_from_counts(&mismatch_counts, regs),
        },
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::world_core::test_support::synthetic_26_3_test_provider;
    use crate::world_core::worldgen::ResolvedWorldgenRegistry;

    fn test_regs() -> ResolvedWorldgenRegistry {
        ResolvedWorldgenRegistry::from_provider(Arc::new(synthetic_26_3_test_provider()))
            .expect("synthetic registries")
    }

    #[test]
    fn identical_chunks_report_100_percent_parity() {
        let regs = test_regs();
        let generator = VanillaOverworldGenerator::new(12345);
        let palette = VanillaBlockPalette::default();
        let expected = generator.generate_chunk(0, 0, &palette);
        let actual = generator.generate_chunk(0, 0, &palette);

        let report = compare_chunks(&expected, &actual, &regs);
        assert_eq!(report.biome_cells_matched, report.biome_cells_total);
        assert!((report.biome_match_pct() - 100.0).abs() < f64::EPSILON);
        assert!((report.height_mae - 0.0).abs() < f64::EPSILON);
        assert_eq!(report.height_max_diff, 0);
        assert_eq!(report.solid_voxels_matched, report.total_voxels);
        assert_eq!(report.exact_blocks_matched, report.total_voxels);
        assert!(report.top_mismatches.is_empty());
    }

    #[test]
    fn mutated_chunk_reports_exact_height_biome_and_block_diffs() {
        let regs = test_regs();
        let expected = ChunkColumn::flat();
        let mut actual = ChunkColumn::flat();

        // Raise one column from Y=63 to Y=66 (+3 height) and flip its biome column.
        let bedrock = regs
            .provider()
            .block_by_name("minecraft:bedrock")
            .expect("synthetic bedrock")
            .default_state;
        actual.set_block(0, 64, 0, bedrock);
        actual.set_block(0, 65, 0, bedrock);
        actual.set_block(0, 66, 0, bedrock);
        actual.set_biome_column(0, 0, 7);

        let report = compare_chunks(&expected, &actual, &regs);
        assert_eq!(report.height_max_diff, 3);
        assert!((report.height_mae - (3.0 / 256.0)).abs() < 1e-9);
        assert!((report.height_bias_mean - (3.0 / 256.0)).abs() < 1e-9);
        assert_eq!(report.height_bias_median, 0);
        assert_eq!(
            report.biome_cells_total - report.biome_cells_matched,
            OVERWORLD_SECTIONS * 4
        );
        assert_eq!(report.total_voxels - report.exact_blocks_matched, 3);
        assert_eq!(report.total_voxels - report.solid_voxels_matched, 3);
        assert_eq!(report.top_mismatches.len(), 1);
        assert_eq!(report.top_mismatches[0].count, 3);
        assert_eq!(report.top_mismatches[0].expected_block, "minecraft:air");
        assert_eq!(report.top_mismatches[0].actual_block, "minecraft:bedrock");
    }

    #[test]
    fn checkpoint_roundtrip_has_zero_drift() {
        let regs = test_regs();
        let generator = VanillaOverworldGenerator::new(777);
        let palette = VanillaBlockPalette::default();
        let expected = generator.generate_chunk(1, -1, &palette);

        let mut bytes = Vec::new();
        expected.encode_raw_checkpoint(&mut bytes);
        let decoded = ChunkColumn::decode_raw_checkpoint(&bytes).expect("decode checkpoint");

        let report = compare_chunks(&expected, &decoded, &regs);
        assert_eq!(report.biome_cells_matched, report.biome_cells_total);
        assert_eq!(report.exact_blocks_matched, report.total_voxels);
        assert_eq!(report.height_max_diff, 0);
    }

    #[test]
    fn cross_seed_comparison_formats_diagnostic_report() {
        let regs = test_regs();
        let palette = VanillaBlockPalette::default();
        let c1 = VanillaOverworldGenerator::new(1).generate_chunk(0, 0, &palette);
        let c2 = VanillaOverworldGenerator::new(99999).generate_chunk(0, 0, &palette);

        let report = compare_chunks(&c1, &c2, &regs);
        assert!(report.exact_blocks_matched < report.total_voxels);
        let text = report.format_report();
        assert!(text.contains("biomes="));
        assert!(text.contains("height_mae="));
        assert!(text.contains("top_mismatches:"));
    }
}
