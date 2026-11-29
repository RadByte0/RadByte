//! Datapack loot table roller and `.mcfunction` parser.

use std::path::{Component, Path, PathBuf};

/// A single weighted drop entry in a [`LootPool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LootEntry {
    /// Namespaced item ID (e.g. `minecraft:diamond`).
    pub item_id: String,
    /// Relative selection weight (`>= 1`).
    pub weight: u32,
    /// Minimum dropped count.
    pub min_count: i32,
    /// Maximum dropped count.
    pub max_count: i32,
}

/// A loot pool rolled `rolls` times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LootPool {
    /// Number of rolls for this pool.
    pub rolls: u32,
    /// Candidate entries in this pool.
    pub entries: Vec<LootEntry>,
}

/// A datapack loot table composed of one or more [`LootPool`]s.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LootTable {
    /// Pools evaluated when rolling this table.
    pub pools: Vec<LootPool>,
}

impl LootTable {
    /// Deterministically rolls item drops `(item_id, count)` using `seed`.
    #[must_use]
    pub fn roll(&self, mut seed: u64) -> Vec<(String, i32)> {
        let mut drops = Vec::new();
        for pool in &self.pools {
            let total_weight: u64 = pool
                .entries
                .iter()
                .map(|e| u64::from(e.weight.max(1)))
                .sum();
            if total_weight == 0 {
                continue;
            }
            for _ in 0..pool.rolls {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let mut target = (seed >> 16) % total_weight;
                for entry in &pool.entries {
                    let w = u64::from(entry.weight.max(1));
                    if target < w {
                        let min_c = entry.min_count.max(0);
                        let max_c = entry.max_count.max(min_c);
                        let span = u64::try_from(max_c - min_c + 1).unwrap_or(1);
                        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                        let count = min_c + i32::try_from((seed >> 16) % span).unwrap_or(0);
                        if count > 0 {
                            drops.push((entry.item_id.clone(), count));
                        }
                        break;
                    }
                    target -= w;
                }
            }
        }
        drops
    }
}

/// Parses `.mcfunction` text into executable command lines (strips `#` comments, blanks, and leading `/`).
#[must_use]
pub fn parse_mcfunction(source: &str) -> Vec<String> {
    source
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.strip_prefix('/').unwrap_or(line).trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Resolves `<world_dir>/datapacks/functions/<id>.mcfunction` safely without path traversal.
#[must_use]
pub fn resolve_mcfunction_path(world_dir: &Path, id: &str) -> Option<PathBuf> {
    let rel = id.trim().strip_prefix("minecraft:").unwrap_or(id.trim());
    let rel = rel.strip_suffix(".mcfunction").unwrap_or(rel);
    if rel.is_empty() || rel.contains('\\') || rel.contains(':') {
        return None;
    }
    let rel_path = Path::new(rel);
    if rel_path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(
        world_dir
            .join("datapacks")
            .join("functions")
            .join(format!("{rel}.mcfunction")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loot_table_rolls_within_bounds_and_mcfunction_parses_safely() {
        let table = LootTable {
            pools: vec![LootPool {
                rolls: 2,
                entries: vec![
                    LootEntry {
                        item_id: "minecraft:iron_ingot".into(),
                        weight: 3,
                        min_count: 1,
                        max_count: 3,
                    },
                    LootEntry {
                        item_id: "minecraft:gold_ingot".into(),
                        weight: 1,
                        min_count: 1,
                        max_count: 2,
                    },
                ],
            }],
        };
        let drops = table.roll(12345);
        assert_eq!(drops.len(), 2);
        for (_, count) in &drops {
            assert!((1..=3).contains(count));
        }

        let cmds = parse_mcfunction("# header\n\n/say hi\n  xp add @p 5 points \n# end\n");
        assert_eq!(cmds, vec!["say hi", "xp add @p 5 points"]);

        assert!(resolve_mcfunction_path(Path::new("world"), "../secret").is_none());
        assert!(resolve_mcfunction_path(Path::new("world"), "minecraft:kit/starter").is_some());
    }
}
