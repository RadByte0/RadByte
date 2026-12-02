//! 6D Multi-Noise climate sampling and Overworld biome lookup.

/// 6D climate point (`temperature`, `humidity`, `continentalness`, `erosion`, `depth`, `weirdness`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClimatePoint {
    pub temperature: f64,
    pub humidity: f64,
    pub continentalness: f64,
    pub erosion: f64,
    pub depth: f64,
    pub weirdness: f64,
}

impl ClimatePoint {
    /// Squared 6D Euclidean distance.
    #[must_use]
    pub fn distance_sq(self, other: Self) -> f64 {
        let dt = self.temperature - other.temperature;
        let dh = self.humidity - other.humidity;
        let dc = self.continentalness - other.continentalness;
        let de = self.erosion - other.erosion;
        let dd = self.depth - other.depth;
        let dw = self.weirdness - other.weirdness;
        dt * dt + dh * dh + dc * dc + de * de + dd * dd + dw * dw
    }
}

/// Vanilla Overworld surface, mountain, ocean, river, and cave biomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VanillaBiome {
    Plains,
    Forest,
    Desert,
    Taiga,
    SnowyPlains,
    Badlands,
    Beach,
    River,
    Ocean,
    DeepOcean,
    StonyPeaks,
    SnowyPeaks,
    LushCaves,
    DripstoneCaves,
    DeepDark,
}

const BIOME_TARGETS: &[(VanillaBiome, ClimatePoint)] = &[
    (
        VanillaBiome::DeepOcean,
        ClimatePoint {
            temperature: 0.0,
            humidity: 0.0,
            continentalness: -0.75,
            erosion: 0.0,
            depth: 0.0,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::Ocean,
        ClimatePoint {
            temperature: 0.0,
            humidity: 0.0,
            continentalness: -0.35,
            erosion: 0.0,
            depth: 0.0,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::Beach,
        ClimatePoint {
            temperature: 0.2,
            humidity: 0.0,
            continentalness: -0.10,
            erosion: 0.2,
            depth: 0.0,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::River,
        ClimatePoint {
            temperature: 0.0,
            humidity: 0.1,
            continentalness: 0.10,
            erosion: 0.4,
            depth: 0.0,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::Plains,
        ClimatePoint {
            temperature: 0.1,
            humidity: 0.0,
            continentalness: 0.25,
            erosion: 0.1,
            depth: 0.0,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::Forest,
        ClimatePoint {
            temperature: 0.1,
            humidity: 0.45,
            continentalness: 0.30,
            erosion: 0.1,
            depth: 0.0,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::Desert,
        ClimatePoint {
            temperature: 0.75,
            humidity: -0.60,
            continentalness: 0.30,
            erosion: 0.2,
            depth: 0.0,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::Badlands,
        ClimatePoint {
            temperature: 0.85,
            humidity: -0.70,
            continentalness: 0.50,
            erosion: -0.2,
            depth: 0.0,
            weirdness: 0.3,
        },
    ),
    (
        VanillaBiome::Taiga,
        ClimatePoint {
            temperature: -0.35,
            humidity: 0.30,
            continentalness: 0.30,
            erosion: 0.0,
            depth: 0.0,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::SnowyPlains,
        ClimatePoint {
            temperature: -0.75,
            humidity: -0.10,
            continentalness: 0.30,
            erosion: 0.2,
            depth: 0.0,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::StonyPeaks,
        ClimatePoint {
            temperature: 0.1,
            humidity: -0.2,
            continentalness: 0.65,
            erosion: -0.65,
            depth: 0.0,
            weirdness: 0.65,
        },
    ),
    (
        VanillaBiome::SnowyPeaks,
        ClimatePoint {
            temperature: -0.65,
            humidity: 0.0,
            continentalness: 0.65,
            erosion: -0.65,
            depth: 0.0,
            weirdness: 0.65,
        },
    ),
    (
        VanillaBiome::LushCaves,
        ClimatePoint {
            temperature: 0.1,
            humidity: 0.80,
            continentalness: 0.30,
            erosion: 0.0,
            depth: 0.55,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::DripstoneCaves,
        ClimatePoint {
            temperature: 0.1,
            humidity: -0.30,
            continentalness: 0.55,
            erosion: 0.0,
            depth: 0.55,
            weirdness: 0.0,
        },
    ),
    (
        VanillaBiome::DeepDark,
        ClimatePoint {
            temperature: 0.0,
            humidity: 0.0,
            continentalness: 0.50,
            erosion: -0.50,
            depth: 0.90,
            weirdness: 0.0,
        },
    ),
];

/// Nearest-neighbor 6D climate biome lookup.
#[must_use]
pub fn lookup_biome(point: ClimatePoint) -> VanillaBiome {
    let mut best = VanillaBiome::Plains;
    let mut best_dist = f64::MAX;
    for &(biome, target) in BIOME_TARGETS {
        let d = point.distance_sq(target);
        if d < best_dist {
            best_dist = d;
            best = biome;
        }
    }
    best
}
