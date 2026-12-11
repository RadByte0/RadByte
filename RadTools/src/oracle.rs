//! `oracle-worldgen` command: compares a Vanilla `.mca` world against RadByte's
//! Overworld generator and prints the parity table.

use std::path::PathBuf;
use std::sync::Arc;

use rad_core::version_package::LoadedVersionPackage;
use rad_version_26_3::registries::{ArcPackageRegistryProvider, Version26_3Registries};
use rad_version_26_3::world::vanilla::VanillaOverworldGenerator;
use rad_version_26_3::world::vanilla::biome::OverworldBiomeTable;
use rad_version_26_3::world::vanilla::datapack::VanillaDatapack;
use rad_version_26_3::world::vanilla::oracle::compare_vanilla_region_dir_with_generator;

/// Parsed `oracle-worldgen` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldgenOracleArgs {
    /// Vanilla world directory containing `region/*.mca`.
    pub world_dir: PathBuf,
    /// World seed used to initialize the RadByte generator.
    pub seed: i64,
    /// Version package directory (`versions/<version>`).
    pub package: PathBuf,
    /// Chunk radius around the origin (`-radius..=radius` on both axes).
    pub radius: i32,
    /// Optional vanilla datapack (server jar or extracted `data/minecraft/worldgen`).
    pub datapack: Option<PathBuf>,
    /// Optional `biome_parameters` report used for the real multi-noise parameter list.
    pub biome_parameters: Option<PathBuf>,
    /// Whether to enable the datapack's data-driven placed-feature ore pass.
    pub data_driven_features: bool,
    /// Whether to enable the statistical worm carver pass.
    pub statistical_carvers: bool,
}

impl WorldgenOracleArgs {
    /// Parses `--world-dir`, `--seed`, `--package` and the optional `--radius`,
    /// `--datapack`, `--biome-parameters`, `--data-driven-features` and
    /// `--statistical-carvers` flags.
    pub fn parse(args: &[std::ffi::OsString]) -> Result<Self, String> {
        let mut world_dir = None;
        let mut seed = None;
        let mut package = None;
        let mut radius = 2_i32;
        let mut datapack = None;
        let mut biome_parameters = None;
        let mut data_driven_features = false;
        let mut statistical_carvers = false;
        let mut iter = args.iter();
        while let Some(flag) = iter.next() {
            if flag.to_str() == Some("--data-driven-features") {
                data_driven_features = true;
                continue;
            }
            if flag.to_str() == Some("--statistical-carvers") {
                statistical_carvers = true;
                continue;
            }
            let value = iter
                .next()
                .and_then(|value| value.to_str())
                .ok_or_else(|| format!("missing value for {}", flag.to_string_lossy()))?;
            match flag.to_str() {
                Some("--world-dir") => world_dir = Some(PathBuf::from(value)),
                Some("--seed") => {
                    seed = Some(
                        value
                            .parse::<i64>()
                            .map_err(|e| format!("invalid --seed '{value}': {e}"))?,
                    );
                }
                Some("--package") => package = Some(PathBuf::from(value)),
                Some("--radius") => {
                    radius = value
                        .parse::<i32>()
                        .map_err(|e| format!("invalid --radius '{value}': {e}"))?;
                }
                Some("--datapack") => datapack = Some(PathBuf::from(value)),
                Some("--biome-parameters") => biome_parameters = Some(PathBuf::from(value)),
                other => return Err(format!("unknown flag {other:?}")),
            }
        }
        Ok(Self {
            world_dir: world_dir.ok_or("--world-dir is required")?,
            seed: seed.ok_or("--seed is required")?,
            package: package.ok_or("--package is required")?,
            radius: radius.clamp(0, 32),
            datapack,
            biome_parameters,
            data_driven_features,
            statistical_carvers,
        })
    }

    /// Chunk coordinates covered by the requested radius.
    #[must_use]
    pub fn chunk_coords(&self) -> Vec<(i32, i32)> {
        let mut chunks = Vec::new();
        for cx in -self.radius..=self.radius {
            for cz in -self.radius..=self.radius {
                chunks.push((cx, cz));
            }
        }
        chunks
    }
}

/// Runs the worldgen oracle and returns the formatted parity report.
pub fn run(args: &WorldgenOracleArgs) -> Result<String, String> {
    let package = LoadedVersionPackage::load_from_package_dir(&args.package)
        .map_err(|e| format!("cannot load version package: {e}"))?;
    let provider = Arc::new(ArcPackageRegistryProvider(Arc::new(package)));
    let regs = Version26_3Registries::from_provider(provider, false)
        .map_err(|e| format!("cannot resolve 26.3 registries: {e}"))?;
    let generator = match &args.datapack {
        Some(path) => {
            let pack = VanillaDatapack::load_from_jar_or_fallback(Some(path));
            VanillaOverworldGenerator::from_datapack_checked(
                args.seed,
                &pack,
                regs.provider().as_ref(),
            )?
        }
        None => VanillaOverworldGenerator::new(args.seed),
    };
    let generator = generator.with_data_driven_features(args.data_driven_features);
    let generator = generator.with_statistical_carvers(args.statistical_carvers);
    let generator = match &args.biome_parameters {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let json: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| format!("invalid biome parameters JSON: {e}"))?;
            let table = OverworldBiomeTable::from_report_json(&json)?;
            generator.with_biome_parameters(table)
        }
        None => generator,
    };
    let report = compare_vanilla_region_dir_with_generator(
        &args.world_dir,
        &generator,
        &args.chunk_coords(),
        &regs,
    )
    .map_err(|e| format!("cannot compare region directory: {e:?}"))?;
    Ok(report.format_report())
}

/// Entry point used by `main`: parses arguments, runs the oracle and prints the table.
pub fn command(args: &[std::ffi::OsString]) -> Result<(), String> {
    let parsed = WorldgenOracleArgs::parse(args)?;
    println!("{}", run(&parsed)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rad_core::registry_provider::{
        BlockRegistryEntry, RegistryProvider, RegistryProviderError, RegistryTagSet, TagDefinition,
        VersionMetadata,
    };
    use rad_version_26_3::registries::synthetic_26_3_test_provider;
    use rad_version_26_3::world::anvil::AnvilRegion;
    use rad_version_26_3::world::vanilla::oracle::compare_vanilla_region_dir;
    use rad_version_26_3::world::vanilla::{VanillaBlockPalette, VanillaOverworldGenerator};

    /// Synthetic provider extended with every block `WorldgenPalette` requires.
    struct OracleTestProvider {
        blocks: Vec<BlockRegistryEntry>,
    }

    impl OracleTestProvider {
        fn new() -> Self {
            let base = synthetic_26_3_test_provider();
            let mut blocks = Vec::new();
            let mut next_state = 0u16;
            let mut idx = 0u16;
            while let Some(entry) = base.block_by_state(idx) {
                let count = entry.max_state - entry.min_state + 1;
                blocks.push(BlockRegistryEntry {
                    block_id: blocks.len() as u16,
                    name: entry.name.clone(),
                    default_state: next_state,
                    min_state: next_state,
                    max_state: next_state + count - 1,
                });
                next_state += count;
                idx = entry.max_state + 1;
            }
            for name in [
                "minecraft:stone",
                "minecraft:dirt",
                "minecraft:grass_block",
                "minecraft:coal_ore",
                "minecraft:iron_ore",
                "minecraft:diamond_ore",
                "minecraft:oak_log",
                "minecraft:oak_leaves",
                "minecraft:netherrack",
                "minecraft:soul_sand",
                "minecraft:basalt",
                "minecraft:blackstone",
                "minecraft:crimson_nylium",
                "minecraft:warped_nylium",
                "minecraft:ancient_debris",
                "minecraft:end_stone",
                "minecraft:deepslate",
                "minecraft:sandstone",
                "minecraft:cobblestone",
                "minecraft:obsidian",
                "minecraft:oak_planks",
                "minecraft:stone_bricks",
                "minecraft:purpur_block",
                "minecraft:chorus_plant",
            ] {
                if blocks.iter().any(|block| block.name == name) {
                    continue;
                }
                blocks.push(BlockRegistryEntry {
                    block_id: blocks.len() as u16,
                    name: name.to_owned(),
                    default_state: next_state,
                    min_state: next_state,
                    max_state: next_state,
                });
                next_state += 1;
            }
            Self { blocks }
        }
    }

    impl RegistryProvider for OracleTestProvider {
        fn metadata(&self) -> VersionMetadata {
            synthetic_26_3_test_provider().metadata()
        }

        fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
            self.blocks.iter().find(|block| block.name == name).cloned()
        }

        fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
            self.blocks
                .iter()
                .find(|block| state >= block.min_state && state <= block.max_state)
                .cloned()
        }

        fn item_by_name(&self, name: &str) -> Option<i32> {
            synthetic_26_3_test_provider().item_by_name(name)
        }

        fn item_name_by_id(&self, _id: i32) -> Option<&str> {
            None
        }

        fn entity_by_name(&self, name: &str) -> Option<i32> {
            synthetic_26_3_test_provider().entity_by_name(name)
        }

        fn menu_by_name(&self, name: &str) -> Option<i32> {
            synthetic_26_3_test_provider().menu_by_name(name)
        }

        fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            Ok(Vec::new())
        }

        fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            Ok(Vec::new())
        }

        fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
            Ok(Vec::new())
        }
    }

    fn test_regs() -> Arc<Version26_3Registries> {
        Arc::new(
            Version26_3Registries::from_provider(Arc::new(OracleTestProvider::new()), true)
                .expect("oracle test registries"),
        )
    }

    fn temp_world(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rad-tools-oracle-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ))
    }

    #[test]
    fn parses_required_and_optional_flags() {
        let args: Vec<std::ffi::OsString> = [
            "--world-dir",
            "world",
            "--seed",
            "-42",
            "--package",
            "versions/26.3",
            "--radius",
            "3",
            "--data-driven-features",
            "--statistical-carvers",
        ]
        .iter()
        .map(Into::into)
        .collect();
        let parsed = WorldgenOracleArgs::parse(&args).unwrap();
        assert_eq!(parsed.world_dir, PathBuf::from("world"));
        assert_eq!(parsed.seed, -42);
        assert_eq!(parsed.package, PathBuf::from("versions/26.3"));
        assert_eq!(parsed.radius, 3);
        assert!(parsed.data_driven_features);
        assert!(parsed.statistical_carvers);
        assert_eq!(parsed.chunk_coords().len(), 49);
        assert!(WorldgenOracleArgs::parse(&[]).is_err());
    }

    #[test]
    fn compares_written_region_chunk_against_generator() {
        let regs = test_regs();
        let worldgen = rad_version_26_3::world::worldgen::WorldgenPalette::from_provider(
            regs.provider().as_ref(),
        )
        .expect("worldgen palette");
        let palette = VanillaBlockPalette::from_worldgen(&worldgen);
        let seed = 4242;
        let generator = VanillaOverworldGenerator::new(seed);
        let chunk = generator.generate_chunk(0, 0, &palette);

        let world_dir = temp_world("region");
        AnvilRegion::write_chunk_payload(
            &world_dir,
            0,
            0,
            &chunk.encode_storage_bytes().expect("encode chunk"),
        )
        .expect("write region payload");

        let report = compare_vanilla_region_dir(&world_dir, seed, &[(0, 0), (1, 1)], regs.as_ref())
            .expect("compare region");
        assert_eq!(report.chunks_compared, 1);
        assert_eq!(report.chunks_missing, 1);
        assert_eq!(
            report.aggregate.exact_blocks_matched,
            report.aggregate.total_voxels
        );
        assert_eq!(report.aggregate.height_max_diff, 0);

        let _ = std::fs::remove_dir_all(&world_dir);
    }

    #[test]
    fn missing_world_directory_reports_no_chunks() {
        let regs = test_regs();
        let world_dir = temp_world("missing");
        let report =
            compare_vanilla_region_dir(&world_dir, 1, &[(0, 0)], regs.as_ref()).expect("compare");
        assert_eq!(report.chunks_compared, 0);
        assert_eq!(report.chunks_missing, 1);
    }
}
