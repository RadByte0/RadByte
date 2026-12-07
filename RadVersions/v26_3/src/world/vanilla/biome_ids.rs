//! Biome registry IDs used by world generation.
//!
//! IDs are indices into the `minecraft:worldgen/biome` synchronized registry
//! sent during configuration, so every chunk biome reference must come from
//! here. When the version package carries no biome registry (legacy packages)
//! every ID resolves to `0`, matching the plains-only fallback registry.

use rad_core::registry_provider::RegistryProvider;

use super::biome::VanillaBiome;
use super::end::EndBiome;
use super::nether::NetherBiome;

macro_rules! biome_ids {
    ($($field:ident => $name:literal),* $(,)?) => {
        /// Resolved registry IDs for every biome produced by the generators.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct BiomeIds {
            $(
                #[doc = concat!("`", $name, "`")]
                pub $field: u16,
            )*
        }

        impl Default for BiomeIds {
            fn default() -> Self {
                Self { $($field: 0,)* }
            }
        }

        impl BiomeIds {
            /// Resolves every biome ID from `provider`, falling back to the
            /// plains ID (or `0`) when the registry data is unavailable.
            #[must_use]
            pub fn resolve(provider: &dyn RegistryProvider) -> Self {
                let plains = provider
                    .biome_by_name("minecraft:plains")
                    .and_then(|id| u16::try_from(id).ok())
                    .unwrap_or(0);
                let mut ids = Self { $($field: plains,)* };
                $(
                    ids.$field = provider
                        .biome_by_name($name)
                        .and_then(|id| u16::try_from(id).ok())
                        .unwrap_or(plains);
                )*
                ids
            }
        }
    };
}

biome_ids! {
    plains => "minecraft:plains",
    sunflower_plains => "minecraft:sunflower_plains",
    forest => "minecraft:forest",
    flower_forest => "minecraft:flower_forest",
    birch_forest => "minecraft:birch_forest",
    dark_forest => "minecraft:dark_forest",
    pale_garden => "minecraft:pale_garden",
    old_growth_birch_forest => "minecraft:old_growth_birch_forest",
    old_growth_pine_taiga => "minecraft:old_growth_pine_taiga",
    old_growth_spruce_taiga => "minecraft:old_growth_spruce_taiga",
    desert => "minecraft:desert",
    swamp => "minecraft:swamp",
    mangrove_swamp => "minecraft:mangrove_swamp",
    taiga => "minecraft:taiga",
    snowy_taiga => "minecraft:snowy_taiga",
    snowy_plains => "minecraft:snowy_plains",
    ice_spikes => "minecraft:ice_spikes",
    savanna => "minecraft:savanna",
    savanna_plateau => "minecraft:savanna_plateau",
    windswept_hills => "minecraft:windswept_hills",
    windswept_gravelly_hills => "minecraft:windswept_gravelly_hills",
    windswept_forest => "minecraft:windswept_forest",
    windswept_savanna => "minecraft:windswept_savanna",
    jungle => "minecraft:jungle",
    sparse_jungle => "minecraft:sparse_jungle",
    bamboo_jungle => "minecraft:bamboo_jungle",
    badlands => "minecraft:badlands",
    eroded_badlands => "minecraft:eroded_badlands",
    wooded_badlands => "minecraft:wooded_badlands",
    meadow => "minecraft:meadow",
    cherry_grove => "minecraft:cherry_grove",
    grove => "minecraft:grove",
    snowy_slopes => "minecraft:snowy_slopes",
    jagged_peaks => "minecraft:jagged_peaks",
    beach => "minecraft:beach",
    snowy_beach => "minecraft:snowy_beach",
    stony_shore => "minecraft:stony_shore",
    river => "minecraft:river",
    frozen_river => "minecraft:frozen_river",
    warm_ocean => "minecraft:warm_ocean",
    lukewarm_ocean => "minecraft:lukewarm_ocean",
    deep_lukewarm_ocean => "minecraft:deep_lukewarm_ocean",
    ocean => "minecraft:ocean",
    deep_ocean => "minecraft:deep_ocean",
    cold_ocean => "minecraft:cold_ocean",
    deep_cold_ocean => "minecraft:deep_cold_ocean",
    frozen_ocean => "minecraft:frozen_ocean",
    deep_frozen_ocean => "minecraft:deep_frozen_ocean",
    mushroom_fields => "minecraft:mushroom_fields",
    stony_peaks => "minecraft:stony_peaks",
    snowy_peaks => "minecraft:frozen_peaks",
    lush_caves => "minecraft:lush_caves",
    dripstone_caves => "minecraft:dripstone_caves",
    deep_dark => "minecraft:deep_dark",
    nether_wastes => "minecraft:nether_wastes",
    soul_sand_valley => "minecraft:soul_sand_valley",
    crimson_forest => "minecraft:crimson_forest",
    warped_forest => "minecraft:warped_forest",
    basalt_deltas => "minecraft:basalt_deltas",
    the_end => "minecraft:the_end",
    end_highlands => "minecraft:end_highlands",
    end_midlands => "minecraft:end_midlands",
    end_barrens => "minecraft:end_barrens",
    small_end_islands => "minecraft:small_end_islands",
}

impl BiomeIds {
    /// Registry ID for a biome resource name (`"minecraft:plains"` or `"plains"`),
    /// falling back to `plains`.
    #[must_use]
    pub fn by_name(self, name: &str) -> u16 {
        let bare = name.strip_prefix("minecraft:").unwrap_or(name);
        match bare {
            "plains" => self.plains,
            "sunflower_plains" => self.sunflower_plains,
            "forest" => self.forest,
            "flower_forest" => self.flower_forest,
            "birch_forest" => self.birch_forest,
            "dark_forest" => self.dark_forest,
            "pale_garden" => self.pale_garden,
            "old_growth_birch_forest" => self.old_growth_birch_forest,
            "old_growth_pine_taiga" => self.old_growth_pine_taiga,
            "old_growth_spruce_taiga" => self.old_growth_spruce_taiga,
            "desert" => self.desert,
            "swamp" => self.swamp,
            "mangrove_swamp" => self.mangrove_swamp,
            "taiga" => self.taiga,
            "snowy_taiga" => self.snowy_taiga,
            "snowy_plains" => self.snowy_plains,
            "ice_spikes" => self.ice_spikes,
            "savanna" => self.savanna,
            "savanna_plateau" => self.savanna_plateau,
            "windswept_hills" => self.windswept_hills,
            "windswept_gravelly_hills" => self.windswept_gravelly_hills,
            "windswept_forest" => self.windswept_forest,
            "windswept_savanna" => self.windswept_savanna,
            "jungle" => self.jungle,
            "sparse_jungle" => self.sparse_jungle,
            "bamboo_jungle" => self.bamboo_jungle,
            "badlands" => self.badlands,
            "eroded_badlands" => self.eroded_badlands,
            "wooded_badlands" => self.wooded_badlands,
            "meadow" => self.meadow,
            "cherry_grove" => self.cherry_grove,
            "grove" => self.grove,
            "snowy_slopes" => self.snowy_slopes,
            "frozen_peaks" => self.snowy_peaks,
            "jagged_peaks" => self.jagged_peaks,
            "beach" => self.beach,
            "snowy_beach" => self.snowy_beach,
            "stony_shore" => self.stony_shore,
            "river" => self.river,
            "frozen_river" => self.frozen_river,
            "warm_ocean" => self.warm_ocean,
            "lukewarm_ocean" => self.lukewarm_ocean,
            "deep_lukewarm_ocean" => self.deep_lukewarm_ocean,
            "ocean" => self.ocean,
            "deep_ocean" => self.deep_ocean,
            "cold_ocean" => self.cold_ocean,
            "deep_cold_ocean" => self.deep_cold_ocean,
            "frozen_ocean" => self.frozen_ocean,
            "deep_frozen_ocean" => self.deep_frozen_ocean,
            "mushroom_fields" => self.mushroom_fields,
            "stony_peaks" => self.stony_peaks,
            "lush_caves" => self.lush_caves,
            "dripstone_caves" => self.dripstone_caves,
            "deep_dark" => self.deep_dark,
            "nether_wastes" => self.nether_wastes,
            "soul_sand_valley" => self.soul_sand_valley,
            "crimson_forest" => self.crimson_forest,
            "warped_forest" => self.warped_forest,
            "basalt_deltas" => self.basalt_deltas,
            "the_end" => self.the_end,
            "end_highlands" => self.end_highlands,
            "end_midlands" => self.end_midlands,
            "end_barrens" => self.end_barrens,
            "small_end_islands" => self.small_end_islands,
            _ => self.plains,
        }
    }

    /// Registry ID for an Overworld climate biome.
    #[must_use]
    pub const fn overworld(self, biome: VanillaBiome) -> u16 {
        match biome {
            VanillaBiome::Plains => self.plains,
            VanillaBiome::Forest => self.forest,
            VanillaBiome::Desert => self.desert,
            VanillaBiome::Taiga => self.taiga,
            VanillaBiome::SnowyPlains => self.snowy_plains,
            VanillaBiome::Badlands => self.badlands,
            VanillaBiome::Beach => self.beach,
            VanillaBiome::River => self.river,
            VanillaBiome::Ocean => self.ocean,
            VanillaBiome::DeepOcean => self.deep_ocean,
            VanillaBiome::StonyPeaks => self.stony_peaks,
            VanillaBiome::SnowyPeaks => self.snowy_peaks,
            VanillaBiome::LushCaves => self.lush_caves,
            VanillaBiome::DripstoneCaves => self.dripstone_caves,
            VanillaBiome::DeepDark => self.deep_dark,
        }
    }

    /// Registry ID for a Nether biome.
    #[must_use]
    pub const fn nether(self, biome: NetherBiome) -> u16 {
        match biome {
            NetherBiome::NetherWastes => self.nether_wastes,
            NetherBiome::SoulSandValley => self.soul_sand_valley,
            NetherBiome::CrimsonForest => self.crimson_forest,
            NetherBiome::WarpedForest => self.warped_forest,
            NetherBiome::BasaltDeltas => self.basalt_deltas,
        }
    }

    /// Registry ID for an End biome.
    #[must_use]
    pub const fn end(self, biome: EndBiome) -> u16 {
        match biome {
            EndBiome::TheEnd => self.the_end,
            EndBiome::EndHighlands => self.end_highlands,
            EndBiome::EndMidlands => self.end_midlands,
            EndBiome::EndBarrens => self.end_barrens,
            EndBiome::SmallEndIslands => self.small_end_islands,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rad_core::registry_provider::SyntheticFixtureRegistryProvider;

    #[test]
    fn resolves_to_zero_without_biome_registry_data() {
        let provider = SyntheticFixtureRegistryProvider::minimal_valid();
        let ids = BiomeIds::resolve(&provider);
        assert_eq!(ids, BiomeIds::default());
        assert_eq!(ids.overworld(VanillaBiome::Desert), 0);
        assert_eq!(ids.nether(NetherBiome::BasaltDeltas), 0);
        assert_eq!(ids.end(EndBiome::EndHighlands), 0);
    }
}
