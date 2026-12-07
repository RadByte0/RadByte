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
    forest => "minecraft:forest",
    desert => "minecraft:desert",
    taiga => "minecraft:taiga",
    snowy_plains => "minecraft:snowy_plains",
    badlands => "minecraft:badlands",
    beach => "minecraft:beach",
    river => "minecraft:river",
    ocean => "minecraft:ocean",
    deep_ocean => "minecraft:deep_ocean",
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
