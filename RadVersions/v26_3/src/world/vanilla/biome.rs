//! 6D Multi-Noise climate sampling and Overworld biome lookup.
//!
//! Implements Mojang's `OverworldBiomeBuilder` 6D parameter list (`temperature`,
//! `humidity`, `continentalness`, `erosion`, `depth`, `weirdness`, `offset`)
//! across all 54 Overworld surface, ocean, mountain, and cave biomes, while
//! retaining the coarse [`VanillaBiome`] enum for surface/feature decorators.

use std::sync::OnceLock;

use serde_json::Value;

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

/// Closed 1D climate parameter interval `[min, max]`, matching `Climate.Parameter`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClimateSpan {
    /// Minimum bound of the span.
    pub min: f64,
    /// Maximum bound of the span.
    pub max: f64,
}

impl ClimateSpan {
    /// Degenerate single-point span `[v, v]`.
    #[must_use]
    pub const fn point(v: f64) -> Self {
        Self { min: v, max: v }
    }

    /// Closed interval `[min, max]`.
    #[must_use]
    pub const fn range(min: f64, max: f64) -> Self {
        Self { min, max }
    }

    /// Spanning union of two intervals.
    #[must_use]
    pub const fn span(a: Self, b: Self) -> Self {
        Self {
            min: if a.min < b.min { a.min } else { b.min },
            max: if a.max > b.max { a.max } else { b.max },
        }
    }

    /// Signed distance outside `[min, max]` (`0.0` when inside).
    #[must_use]
    #[inline]
    pub fn distance(self, value: f64) -> f64 {
        if value > self.max {
            value - self.max
        } else if value < self.min {
            self.min - value
        } else {
            0.0
        }
    }
}

/// 6D climate hyperbox + offset associated with a vanilla biome ID.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiomeParameterPoint {
    /// Temperature interval.
    pub temperature: ClimateSpan,
    /// Humidity (vegetation) interval.
    pub humidity: ClimateSpan,
    /// Continentalness interval.
    pub continentalness: ClimateSpan,
    /// Erosion interval.
    pub erosion: ClimateSpan,
    /// Depth interval.
    pub depth: ClimateSpan,
    /// Weirdness (ridges) interval.
    pub weirdness: ClimateSpan,
    /// Fitness tie-breaker offset.
    pub offset: f64,
    /// Target biome resource name (`"minecraft:..."`).
    pub biome: &'static str,
}

impl BiomeParameterPoint {
    /// Squared 6D distance from `p` to this hyperbox plus `offset^2`,
    /// matching Mojang `Climate.ParameterPoint.fitness`.
    #[must_use]
    #[inline]
    pub fn fitness(&self, p: ClimatePoint) -> f64 {
        let dt = self.temperature.distance(p.temperature);
        let dh = self.humidity.distance(p.humidity);
        let dc = self.continentalness.distance(p.continentalness);
        let de = self.erosion.distance(p.erosion);
        let dd = self.depth.distance(p.depth);
        let dw = self.weirdness.distance(p.weirdness);
        dt * dt + dh * dh + dc * dc + de * de + dd * dd + dw * dw + self.offset * self.offset
    }
}

/// Vanilla Overworld `ParameterList` built from `OverworldBiomeBuilder`.
#[derive(Debug, Clone)]
pub struct OverworldBiomeTable {
    entries: Vec<BiomeParameterPoint>,
}

const FULL_RANGE: ClimateSpan = ClimateSpan::range(-1.0, 1.0);

const TEMPERATURES: [ClimateSpan; 5] = [
    ClimateSpan::range(-1.0, -0.45),
    ClimateSpan::range(-0.45, -0.15),
    ClimateSpan::range(-0.15, 0.2),
    ClimateSpan::range(0.2, 0.55),
    ClimateSpan::range(0.55, 1.0),
];

const HUMIDITIES: [ClimateSpan; 5] = [
    ClimateSpan::range(-1.0, -0.35),
    ClimateSpan::range(-0.35, -0.1),
    ClimateSpan::range(-0.1, 0.1),
    ClimateSpan::range(0.1, 0.3),
    ClimateSpan::range(0.3, 1.0),
];

const EROSIONS: [ClimateSpan; 7] = [
    ClimateSpan::range(-1.0, -0.78),
    ClimateSpan::range(-0.78, -0.375),
    ClimateSpan::range(-0.375, -0.2225),
    ClimateSpan::range(-0.2225, 0.05),
    ClimateSpan::range(0.05, 0.45),
    ClimateSpan::range(0.45, 0.55),
    ClimateSpan::range(0.55, 1.0),
];

const FROZEN_RANGE: ClimateSpan = TEMPERATURES[0];
const UNFROZEN_RANGE: ClimateSpan = ClimateSpan::span(TEMPERATURES[1], TEMPERATURES[4]);

const MUSHROOM_FIELDS_CONT: ClimateSpan = ClimateSpan::range(-1.2, -1.05);
const DEEP_OCEAN_CONT: ClimateSpan = ClimateSpan::range(-1.05, -0.455);
const OCEAN_CONT: ClimateSpan = ClimateSpan::range(-0.455, -0.19);
const COAST_CONT: ClimateSpan = ClimateSpan::range(-0.19, -0.11);
const INLAND_CONT: ClimateSpan = ClimateSpan::range(-0.11, 0.55);
const NEAR_INLAND_CONT: ClimateSpan = ClimateSpan::range(-0.11, 0.03);
const MID_INLAND_CONT: ClimateSpan = ClimateSpan::range(0.03, 0.3);
const FAR_INLAND_CONT: ClimateSpan = ClimateSpan::range(0.3, 1.0);

const OCEANS: [[&str; 5]; 2] = [
    [
        "minecraft:deep_frozen_ocean",
        "minecraft:deep_cold_ocean",
        "minecraft:deep_ocean",
        "minecraft:deep_lukewarm_ocean",
        "minecraft:warm_ocean",
    ],
    [
        "minecraft:frozen_ocean",
        "minecraft:cold_ocean",
        "minecraft:ocean",
        "minecraft:lukewarm_ocean",
        "minecraft:warm_ocean",
    ],
];

const MIDDLE_BIOMES: [[&str; 5]; 5] = [
    [
        "minecraft:snowy_plains",
        "minecraft:snowy_plains",
        "minecraft:snowy_plains",
        "minecraft:snowy_taiga",
        "minecraft:taiga",
    ],
    [
        "minecraft:plains",
        "minecraft:plains",
        "minecraft:forest",
        "minecraft:taiga",
        "minecraft:old_growth_spruce_taiga",
    ],
    [
        "minecraft:flower_forest",
        "minecraft:plains",
        "minecraft:forest",
        "minecraft:birch_forest",
        "minecraft:dark_forest",
    ],
    [
        "minecraft:savanna",
        "minecraft:savanna",
        "minecraft:forest",
        "minecraft:jungle",
        "minecraft:jungle",
    ],
    [
        "minecraft:desert",
        "minecraft:desert",
        "minecraft:desert",
        "minecraft:desert",
        "minecraft:desert",
    ],
];

const MIDDLE_BIOMES_VARIANT: [[Option<&str>; 5]; 5] = [
    [
        Some("minecraft:ice_spikes"),
        None,
        Some("minecraft:snowy_taiga"),
        None,
        None,
    ],
    [
        None,
        None,
        None,
        None,
        Some("minecraft:old_growth_pine_taiga"),
    ],
    [
        Some("minecraft:sunflower_plains"),
        None,
        None,
        Some("minecraft:old_growth_birch_forest"),
        None,
    ],
    [
        None,
        None,
        Some("minecraft:plains"),
        Some("minecraft:sparse_jungle"),
        Some("minecraft:bamboo_jungle"),
    ],
    [None, None, None, None, None],
];

const PLATEAU_BIOMES: [[&str; 5]; 5] = [
    [
        "minecraft:snowy_plains",
        "minecraft:snowy_plains",
        "minecraft:snowy_plains",
        "minecraft:snowy_taiga",
        "minecraft:snowy_taiga",
    ],
    [
        "minecraft:meadow",
        "minecraft:meadow",
        "minecraft:forest",
        "minecraft:taiga",
        "minecraft:old_growth_spruce_taiga",
    ],
    [
        "minecraft:meadow",
        "minecraft:meadow",
        "minecraft:meadow",
        "minecraft:meadow",
        "minecraft:pale_garden",
    ],
    [
        "minecraft:savanna_plateau",
        "minecraft:savanna_plateau",
        "minecraft:forest",
        "minecraft:forest",
        "minecraft:jungle",
    ],
    [
        "minecraft:badlands",
        "minecraft:badlands",
        "minecraft:badlands",
        "minecraft:wooded_badlands",
        "minecraft:wooded_badlands",
    ],
];

const PLATEAU_BIOMES_VARIANT: [[Option<&str>; 5]; 5] = [
    [Some("minecraft:ice_spikes"), None, None, None, None],
    [
        Some("minecraft:cherry_grove"),
        None,
        Some("minecraft:meadow"),
        Some("minecraft:meadow"),
        Some("minecraft:old_growth_pine_taiga"),
    ],
    [
        Some("minecraft:cherry_grove"),
        Some("minecraft:cherry_grove"),
        Some("minecraft:forest"),
        Some("minecraft:birch_forest"),
        None,
    ],
    [None, None, None, None, None],
    [
        Some("minecraft:eroded_badlands"),
        Some("minecraft:eroded_badlands"),
        None,
        None,
        None,
    ],
];

const SHATTERED_BIOMES: [[Option<&str>; 5]; 5] = [
    [
        Some("minecraft:windswept_gravelly_hills"),
        Some("minecraft:windswept_gravelly_hills"),
        Some("minecraft:windswept_hills"),
        Some("minecraft:windswept_forest"),
        Some("minecraft:windswept_forest"),
    ],
    [
        Some("minecraft:windswept_gravelly_hills"),
        Some("minecraft:windswept_gravelly_hills"),
        Some("minecraft:windswept_hills"),
        Some("minecraft:windswept_forest"),
        Some("minecraft:windswept_forest"),
    ],
    [
        Some("minecraft:windswept_hills"),
        Some("minecraft:windswept_hills"),
        Some("minecraft:windswept_hills"),
        Some("minecraft:windswept_forest"),
        Some("minecraft:windswept_forest"),
    ],
    [None, None, None, None, None],
    [None, None, None, None, None],
];

fn pick_middle_biome(t: usize, h: usize, w: ClimateSpan) -> &'static str {
    if w.max < 0.0 {
        MIDDLE_BIOMES[t][h]
    } else {
        MIDDLE_BIOMES_VARIANT[t][h].unwrap_or(MIDDLE_BIOMES[t][h])
    }
}

fn pick_middle_or_badlands_if_hot(t: usize, h: usize, w: ClimateSpan) -> &'static str {
    if t == 4 {
        pick_badlands_biome(h, w)
    } else {
        pick_middle_biome(t, h, w)
    }
}

fn pick_middle_or_badlands_or_slope_if_cold(t: usize, h: usize, w: ClimateSpan) -> &'static str {
    if t == 0 {
        pick_slope_biome(t, h, w)
    } else {
        pick_middle_or_badlands_if_hot(t, h, w)
    }
}

fn pick_badlands_biome(h: usize, w: ClimateSpan) -> &'static str {
    if h < 2 {
        if w.max < 0.0 {
            "minecraft:badlands"
        } else {
            "minecraft:eroded_badlands"
        }
    } else if h < 3 {
        "minecraft:badlands"
    } else {
        "minecraft:wooded_badlands"
    }
}

fn pick_plateau_biome(t: usize, h: usize, w: ClimateSpan) -> &'static str {
    if w.max >= 0.0
        && let Some(variant) = PLATEAU_BIOMES_VARIANT[t][h]
    {
        return variant;
    }
    PLATEAU_BIOMES[t][h]
}

fn pick_slope_biome(t: usize, h: usize, w: ClimateSpan) -> &'static str {
    if t >= 3 {
        pick_plateau_biome(t, h, w)
    } else if h <= 1 {
        "minecraft:snowy_slopes"
    } else {
        "minecraft:grove"
    }
}

fn pick_peak_biome(t: usize, h: usize, w: ClimateSpan) -> &'static str {
    if t <= 2 {
        if w.max < 0.0 {
            "minecraft:jagged_peaks"
        } else {
            "minecraft:frozen_peaks"
        }
    } else if t == 3 {
        "minecraft:stony_peaks"
    } else {
        pick_badlands_biome(h, w)
    }
}

fn pick_beach_biome(t: usize) -> &'static str {
    if t == 0 {
        "minecraft:snowy_beach"
    } else if t == 4 {
        "minecraft:desert"
    } else {
        "minecraft:beach"
    }
}

fn pick_shattered_biome(t: usize, h: usize, w: ClimateSpan) -> &'static str {
    SHATTERED_BIOMES[t][h].unwrap_or_else(|| pick_middle_biome(t, h, w))
}

fn pick_shattered_coast_biome(t: usize, h: usize, w: ClimateSpan) -> &'static str {
    if w.max >= 0.0 {
        pick_middle_biome(t, h, w)
    } else {
        pick_beach_biome(t)
    }
}

fn maybe_pick_windswept_savanna(
    t: usize,
    h: usize,
    w: ClimateSpan,
    fallback: &'static str,
) -> &'static str {
    if t > 1 && h < 4 && w.max >= 0.0 {
        "minecraft:windswept_savanna"
    } else {
        fallback
    }
}

#[allow(clippy::needless_range_loop)]
impl OverworldBiomeTable {
    /// Returns the static Mojang `OverworldBiomeBuilder` 6D parameter table.
    #[must_use]
    pub fn overworld() -> &'static Self {
        static TABLE: OnceLock<OverworldBiomeTable> = OnceLock::new();
        TABLE.get_or_init(Self::build_overworld)
    }

    /// Builds the table from a Mojang `biome_parameters` report
    /// (`{"biomes": [{"biome": "minecraft:...", "parameters": {...}}]}`).
    ///
    /// The report is generated by the vanilla server (`--reports`); when available
    /// it is more faithful than the hand-built [`Self::overworld`] table.
    pub fn from_report_json(root: &Value) -> Result<Self, String> {
        let entries = root["biomes"]
            .as_array()
            .ok_or("biome parameters report is missing 'biomes'")?;
        let span = |parameters: &Value, key: &str| -> Result<ClimateSpan, String> {
            match parameters.get(key) {
                Some(Value::Number(number)) => {
                    Ok(ClimateSpan::point(number.as_f64().unwrap_or(0.0)))
                }
                Some(Value::Array(pair)) if pair.len() == 2 => Ok(ClimateSpan::range(
                    pair[0]
                        .as_f64()
                        .ok_or_else(|| format!("'{key}' min must be a number"))?,
                    pair[1]
                        .as_f64()
                        .ok_or_else(|| format!("'{key}' max must be a number"))?,
                )),
                other => Err(format!("invalid biome parameter '{key}': {other:?}")),
            }
        };
        let mut parsed = Vec::with_capacity(entries.len());
        for entry in entries {
            let parameters = entry
                .get("parameters")
                .ok_or("biome entry without 'parameters'")?;
            let biome = entry["biome"]
                .as_str()
                .ok_or("biome entry without 'biome'")?;
            // The table is long-lived, so leaking one small string per entry keeps
            // the `&'static str` biome names of `BiomeParameterPoint`.
            let biome: &'static str = Box::leak(biome.to_owned().into_boxed_str());
            parsed.push(BiomeParameterPoint {
                temperature: span(parameters, "temperature")?,
                humidity: span(parameters, "humidity")?,
                continentalness: span(parameters, "continentalness")?,
                erosion: span(parameters, "erosion")?,
                depth: span(parameters, "depth")?,
                weirdness: span(parameters, "weirdness")?,
                offset: parameters
                    .get("offset")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                biome,
            });
        }
        Ok(Self { entries: parsed })
    }

    /// Looks up the closest Overworld biome resource name (`"minecraft:..."`) for `point`.
    #[must_use]
    pub fn lookup_name(&self, point: ClimatePoint) -> &'static str {
        let mut best = "minecraft:plains";
        let mut best_fitness = f64::MAX;
        for entry in &self.entries {
            let f = entry.fitness(point);
            if f < best_fitness {
                best_fitness = f;
                best = entry.biome;
            }
        }
        best
    }

    /// Number of 6D parameter boxes in this table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the parameter table is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[allow(clippy::too_many_arguments)]
    fn add_surface_biome(
        &mut self,
        temperature: ClimateSpan,
        humidity: ClimateSpan,
        continentalness: ClimateSpan,
        erosion: ClimateSpan,
        weirdness: ClimateSpan,
        offset: f64,
        biome: &'static str,
    ) {
        for depth in [0.0, 1.0] {
            self.entries.push(BiomeParameterPoint {
                temperature,
                humidity,
                continentalness,
                erosion,
                depth: ClimateSpan::point(depth),
                weirdness,
                offset,
                biome,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_underground_biome(
        &mut self,
        temperature: ClimateSpan,
        humidity: ClimateSpan,
        continentalness: ClimateSpan,
        erosion: ClimateSpan,
        weirdness: ClimateSpan,
        offset: f64,
        biome: &'static str,
    ) {
        self.entries.push(BiomeParameterPoint {
            temperature,
            humidity,
            continentalness,
            erosion,
            depth: ClimateSpan::range(0.2, 0.9),
            weirdness,
            offset,
            biome,
        });
    }

    fn add_off_coast_biomes(&mut self) {
        self.add_surface_biome(
            FULL_RANGE,
            FULL_RANGE,
            MUSHROOM_FIELDS_CONT,
            FULL_RANGE,
            FULL_RANGE,
            0.0,
            "minecraft:mushroom_fields",
        );
        for (i, &t) in TEMPERATURES.iter().enumerate() {
            self.add_surface_biome(
                t,
                FULL_RANGE,
                DEEP_OCEAN_CONT,
                FULL_RANGE,
                FULL_RANGE,
                0.0,
                OCEANS[0][i],
            );
            self.add_surface_biome(
                t,
                FULL_RANGE,
                OCEAN_CONT,
                FULL_RANGE,
                FULL_RANGE,
                0.0,
                OCEANS[1][i],
            );
        }
    }

    fn add_valleys(&mut self, w: ClimateSpan) {
        let frozen_river_or_river = |t: usize| {
            if t == 0 {
                "minecraft:frozen_river"
            } else {
                "minecraft:river"
            }
        };
        let mut add_river =
            |t_span: ClimateSpan, c_span: ClimateSpan, e_span: ClimateSpan, biome: &'static str| {
                self.add_surface_biome(t_span, FULL_RANGE, c_span, e_span, w, 0.0, biome);
            };
        add_river(
            FROZEN_RANGE,
            ClimateSpan::span(COAST_CONT, FAR_INLAND_CONT),
            ClimateSpan::span(EROSIONS[0], EROSIONS[1]),
            "minecraft:frozen_river",
        );
        add_river(
            UNFROZEN_RANGE,
            ClimateSpan::span(COAST_CONT, FAR_INLAND_CONT),
            ClimateSpan::span(EROSIONS[0], EROSIONS[1]),
            "minecraft:river",
        );
        add_river(
            FROZEN_RANGE,
            NEAR_INLAND_CONT,
            ClimateSpan::span(EROSIONS[2], EROSIONS[5]),
            "minecraft:frozen_river",
        );
        add_river(
            UNFROZEN_RANGE,
            NEAR_INLAND_CONT,
            ClimateSpan::span(EROSIONS[2], EROSIONS[5]),
            "minecraft:river",
        );
        add_river(
            FROZEN_RANGE,
            COAST_CONT,
            EROSIONS[6],
            "minecraft:frozen_river",
        );
        add_river(UNFROZEN_RANGE, COAST_CONT, EROSIONS[6], "minecraft:river");
        add_river(
            ClimateSpan::span(TEMPERATURES[1], TEMPERATURES[2]),
            ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
            EROSIONS[6],
            "minecraft:swamp",
        );
        add_river(
            ClimateSpan::span(TEMPERATURES[3], TEMPERATURES[4]),
            ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
            EROSIONS[6],
            "minecraft:mangrove_swamp",
        );

        for t in 0..5 {
            for h in 0..5 {
                let biome = if t == 0 {
                    frozen_river_or_river(t)
                } else {
                    pick_middle_or_badlands_if_hot(t, h, w)
                };
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(MID_INLAND_CONT, FAR_INLAND_CONT),
                    ClimateSpan::span(EROSIONS[2], EROSIONS[5]),
                    w,
                    0.0,
                    biome,
                );
            }
        }
    }

    fn add_low_slice(&mut self, w: ClimateSpan) {
        self.add_surface_biome(
            FULL_RANGE,
            FULL_RANGE,
            COAST_CONT,
            ClimateSpan::span(EROSIONS[0], EROSIONS[2]),
            w,
            0.0,
            "minecraft:stony_shore",
        );
        self.add_surface_biome(
            ClimateSpan::span(TEMPERATURES[1], TEMPERATURES[2]),
            FULL_RANGE,
            ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
            EROSIONS[6],
            w,
            0.0,
            "minecraft:swamp",
        );
        self.add_surface_biome(
            ClimateSpan::span(TEMPERATURES[3], TEMPERATURES[4]),
            FULL_RANGE,
            ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
            EROSIONS[6],
            w,
            0.0,
            "minecraft:mangrove_swamp",
        );

        for t in 0..5 {
            for h in 0..5 {
                let mid = pick_middle_biome(t, h, w);
                let mid_or_bad = pick_middle_or_badlands_if_hot(t, h, w);
                let mid_bad_slope = pick_middle_or_badlands_or_slope_if_cold(t, h, w);
                let beach = pick_beach_biome(t);
                let windswept = maybe_pick_windswept_savanna(t, h, w, mid);
                let shattered_coast = pick_shattered_coast_biome(t, h, w);

                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    NEAR_INLAND_CONT,
                    ClimateSpan::span(EROSIONS[0], EROSIONS[1]),
                    w,
                    0.0,
                    mid_or_bad,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(MID_INLAND_CONT, FAR_INLAND_CONT),
                    ClimateSpan::span(EROSIONS[0], EROSIONS[1]),
                    w,
                    0.0,
                    mid_bad_slope,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    NEAR_INLAND_CONT,
                    ClimateSpan::span(EROSIONS[2], EROSIONS[3]),
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(MID_INLAND_CONT, FAR_INLAND_CONT),
                    ClimateSpan::span(EROSIONS[2], EROSIONS[3]),
                    w,
                    0.0,
                    mid_or_bad,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    COAST_CONT,
                    ClimateSpan::span(EROSIONS[3], EROSIONS[4]),
                    w,
                    0.0,
                    beach,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
                    EROSIONS[4],
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    COAST_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    shattered_coast,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    INLAND_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    windswept,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    FAR_INLAND_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    COAST_CONT,
                    EROSIONS[6],
                    w,
                    0.0,
                    beach,
                );
                if t == 0 {
                    self.add_surface_biome(
                        TEMPERATURES[t],
                        HUMIDITIES[h],
                        ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
                        EROSIONS[6],
                        w,
                        0.0,
                        mid,
                    );
                }
            }
        }
    }

    fn add_mid_slice(&mut self, w: ClimateSpan) {
        self.add_surface_biome(
            FULL_RANGE,
            FULL_RANGE,
            COAST_CONT,
            ClimateSpan::span(EROSIONS[0], EROSIONS[2]),
            w,
            0.0,
            "minecraft:stony_shore",
        );
        self.add_surface_biome(
            ClimateSpan::span(TEMPERATURES[1], TEMPERATURES[2]),
            FULL_RANGE,
            ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
            EROSIONS[6],
            w,
            0.0,
            "minecraft:swamp",
        );
        self.add_surface_biome(
            ClimateSpan::span(TEMPERATURES[3], TEMPERATURES[4]),
            FULL_RANGE,
            ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
            EROSIONS[6],
            w,
            0.0,
            "minecraft:mangrove_swamp",
        );

        for t in 0..5 {
            for h in 0..5 {
                let mid = pick_middle_biome(t, h, w);
                let mid_or_bad = pick_middle_or_badlands_if_hot(t, h, w);
                let mid_bad_slope = pick_middle_or_badlands_or_slope_if_cold(t, h, w);
                let plateau = pick_plateau_biome(t, h, w);
                let beach = pick_beach_biome(t);
                let windswept = maybe_pick_windswept_savanna(t, h, w, mid);
                let shattered = pick_shattered_biome(t, h, w);
                let slope = pick_slope_biome(t, h, w);

                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
                    EROSIONS[0],
                    w,
                    0.0,
                    slope,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(NEAR_INLAND_CONT, MID_INLAND_CONT),
                    EROSIONS[1],
                    w,
                    0.0,
                    mid_bad_slope,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    FAR_INLAND_CONT,
                    EROSIONS[1],
                    w,
                    0.0,
                    if t == 0 { slope } else { plateau },
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    NEAR_INLAND_CONT,
                    EROSIONS[2],
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    MID_INLAND_CONT,
                    EROSIONS[2],
                    w,
                    0.0,
                    mid_or_bad,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    FAR_INLAND_CONT,
                    EROSIONS[2],
                    w,
                    0.0,
                    plateau,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, NEAR_INLAND_CONT),
                    EROSIONS[3],
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(MID_INLAND_CONT, FAR_INLAND_CONT),
                    EROSIONS[3],
                    w,
                    0.0,
                    mid_or_bad,
                );
                if w.max < 0.0 {
                    self.add_surface_biome(
                        TEMPERATURES[t],
                        HUMIDITIES[h],
                        COAST_CONT,
                        EROSIONS[4],
                        w,
                        0.0,
                        beach,
                    );
                    self.add_surface_biome(
                        TEMPERATURES[t],
                        HUMIDITIES[h],
                        ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
                        EROSIONS[4],
                        w,
                        0.0,
                        mid,
                    );
                } else {
                    self.add_surface_biome(
                        TEMPERATURES[t],
                        HUMIDITIES[h],
                        ClimateSpan::span(COAST_CONT, FAR_INLAND_CONT),
                        EROSIONS[4],
                        w,
                        0.0,
                        mid,
                    );
                }
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    COAST_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    shattered,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    INLAND_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    windswept,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    FAR_INLAND_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    shattered,
                );
                if w.max < 0.0 {
                    self.add_surface_biome(
                        TEMPERATURES[t],
                        HUMIDITIES[h],
                        COAST_CONT,
                        EROSIONS[6],
                        w,
                        0.0,
                        beach,
                    );
                } else {
                    self.add_surface_biome(
                        TEMPERATURES[t],
                        HUMIDITIES[h],
                        COAST_CONT,
                        EROSIONS[6],
                        w,
                        0.0,
                        mid,
                    );
                }
                if t == 0 {
                    self.add_surface_biome(
                        TEMPERATURES[t],
                        HUMIDITIES[h],
                        ClimateSpan::span(NEAR_INLAND_CONT, FAR_INLAND_CONT),
                        EROSIONS[6],
                        w,
                        0.0,
                        mid,
                    );
                }
            }
        }
    }

    fn add_high_slice(&mut self, w: ClimateSpan) {
        for t in 0..5 {
            for h in 0..5 {
                let mid = pick_middle_biome(t, h, w);
                let mid_or_bad = pick_middle_or_badlands_if_hot(t, h, w);
                let plateau = pick_plateau_biome(t, h, w);
                let windswept = maybe_pick_windswept_savanna(t, h, w, mid);
                let shattered = pick_shattered_biome(t, h, w);
                let slope = pick_slope_biome(t, h, w);
                let peak = pick_peak_biome(t, h, w);

                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    COAST_CONT,
                    ClimateSpan::span(EROSIONS[0], EROSIONS[1]),
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    NEAR_INLAND_CONT,
                    EROSIONS[0],
                    w,
                    0.0,
                    slope,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(MID_INLAND_CONT, FAR_INLAND_CONT),
                    EROSIONS[0],
                    w,
                    0.0,
                    peak,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    NEAR_INLAND_CONT,
                    EROSIONS[1],
                    w,
                    0.0,
                    mid_or_bad,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(MID_INLAND_CONT, FAR_INLAND_CONT),
                    EROSIONS[1],
                    w,
                    0.0,
                    slope,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, NEAR_INLAND_CONT),
                    ClimateSpan::span(EROSIONS[2], EROSIONS[3]),
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(MID_INLAND_CONT, FAR_INLAND_CONT),
                    EROSIONS[2],
                    w,
                    0.0,
                    plateau,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    MID_INLAND_CONT,
                    EROSIONS[3],
                    w,
                    0.0,
                    mid_or_bad,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    FAR_INLAND_CONT,
                    EROSIONS[3],
                    w,
                    0.0,
                    plateau,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, FAR_INLAND_CONT),
                    EROSIONS[4],
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, NEAR_INLAND_CONT),
                    EROSIONS[5],
                    w,
                    0.0,
                    shattered,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    INLAND_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    windswept,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    FAR_INLAND_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    shattered,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, FAR_INLAND_CONT),
                    EROSIONS[6],
                    w,
                    0.0,
                    mid,
                );
            }
        }
    }

    fn add_peaks(&mut self, w: ClimateSpan) {
        for t in 0..5 {
            for h in 0..5 {
                let mid = pick_middle_biome(t, h, w);
                let mid_or_bad = pick_middle_or_badlands_if_hot(t, h, w);
                let plateau = pick_plateau_biome(t, h, w);
                let windswept = maybe_pick_windswept_savanna(t, h, w, mid);
                let shattered = pick_shattered_biome(t, h, w);
                let slope = pick_slope_biome(t, h, w);
                let peak = pick_peak_biome(t, h, w);

                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, FAR_INLAND_CONT),
                    EROSIONS[0],
                    w,
                    0.0,
                    peak,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, NEAR_INLAND_CONT),
                    EROSIONS[1],
                    w,
                    0.0,
                    slope,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(MID_INLAND_CONT, FAR_INLAND_CONT),
                    EROSIONS[1],
                    w,
                    0.0,
                    peak,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, NEAR_INLAND_CONT),
                    ClimateSpan::span(EROSIONS[2], EROSIONS[3]),
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(MID_INLAND_CONT, FAR_INLAND_CONT),
                    EROSIONS[2],
                    w,
                    0.0,
                    plateau,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    MID_INLAND_CONT,
                    EROSIONS[3],
                    w,
                    0.0,
                    mid_or_bad,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    FAR_INLAND_CONT,
                    EROSIONS[3],
                    w,
                    0.0,
                    plateau,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, FAR_INLAND_CONT),
                    EROSIONS[4],
                    w,
                    0.0,
                    mid,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, NEAR_INLAND_CONT),
                    EROSIONS[5],
                    w,
                    0.0,
                    shattered,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    INLAND_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    windswept,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    FAR_INLAND_CONT,
                    EROSIONS[5],
                    w,
                    0.0,
                    shattered,
                );
                self.add_surface_biome(
                    TEMPERATURES[t],
                    HUMIDITIES[h],
                    ClimateSpan::span(COAST_CONT, FAR_INLAND_CONT),
                    EROSIONS[6],
                    w,
                    0.0,
                    mid,
                );
            }
        }
    }

    fn add_underground_biomes(&mut self) {
        self.add_underground_biome(
            FULL_RANGE,
            FULL_RANGE,
            ClimateSpan::range(0.8, 1.0),
            FULL_RANGE,
            FULL_RANGE,
            0.0,
            "minecraft:dripstone_caves",
        );
        self.add_underground_biome(
            FULL_RANGE,
            ClimateSpan::range(0.7, 1.0),
            FULL_RANGE,
            FULL_RANGE,
            FULL_RANGE,
            0.0,
            "minecraft:lush_caves",
        );
        self.entries.push(BiomeParameterPoint {
            temperature: FULL_RANGE,
            humidity: FULL_RANGE,
            continentalness: FULL_RANGE,
            erosion: ClimateSpan::span(EROSIONS[0], EROSIONS[1]),
            depth: ClimateSpan::point(1.1),
            weirdness: FULL_RANGE,
            offset: 0.0,
            biome: "minecraft:deep_dark",
        });
    }

    fn build_overworld() -> Self {
        let mut table = Self {
            entries: Vec::with_capacity(8192),
        };
        table.add_off_coast_biomes();

        table.add_peaks(ClimateSpan::range(-1.0, -0.933_333_34));
        table.add_high_slice(ClimateSpan::range(-0.933_333_34, -0.766_666_7));
        table.add_mid_slice(ClimateSpan::range(-0.766_666_7, -0.566_666_66));
        table.add_high_slice(ClimateSpan::range(-0.566_666_66, -0.4));
        table.add_mid_slice(ClimateSpan::range(-0.4, -0.266_666_68));
        table.add_low_slice(ClimateSpan::range(-0.266_666_68, -0.05));
        table.add_valleys(ClimateSpan::range(-0.05, 0.05));
        table.add_low_slice(ClimateSpan::range(0.05, 0.266_666_68));
        table.add_mid_slice(ClimateSpan::range(0.266_666_68, 0.4));
        table.add_high_slice(ClimateSpan::range(0.4, 0.566_666_66));
        table.add_mid_slice(ClimateSpan::range(0.566_666_66, 0.766_666_7));
        table.add_high_slice(ClimateSpan::range(0.766_666_7, 0.933_333_34));
        table.add_peaks(ClimateSpan::range(0.933_333_34, 1.0));

        table.add_underground_biomes();
        table
    }
}

/// Coarse Overworld biome categories used by surface/ore/feature decorators.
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

impl VanillaBiome {
    /// Returns a representative namespaced resource name for this coarse biome.
    #[must_use]
    pub fn biome_name(self) -> &'static str {
        match self {
            Self::Plains => "minecraft:plains",
            Self::Forest => "minecraft:forest",
            Self::Desert => "minecraft:desert",
            Self::Taiga => "minecraft:taiga",
            Self::SnowyPlains => "minecraft:snowy_plains",
            Self::Badlands => "minecraft:badlands",
            Self::Beach => "minecraft:beach",
            Self::River => "minecraft:river",
            Self::Ocean => "minecraft:ocean",
            Self::DeepOcean => "minecraft:deep_ocean",
            Self::StonyPeaks => "minecraft:stony_peaks",
            Self::SnowyPeaks => "minecraft:frozen_peaks",
            Self::LushCaves => "minecraft:lush_caves",
            Self::DripstoneCaves => "minecraft:dripstone_caves",
            Self::DeepDark => "minecraft:deep_dark",
        }
    }

    /// Maps any of the 54 Overworld biome names (`"minecraft:..."`) to the closest
    /// coarse [`VanillaBiome`] used by surface and feature decorators.
    #[must_use]
    pub fn from_biome_name(name: &str) -> Self {
        let bare = name.strip_prefix("minecraft:").unwrap_or(name);
        match bare {
            "desert" => Self::Desert,
            "badlands" | "eroded_badlands" | "wooded_badlands" => Self::Badlands,
            "beach" | "snowy_beach" => Self::Beach,
            "river" | "frozen_river" => Self::River,
            "deep_ocean" | "deep_cold_ocean" | "deep_frozen_ocean" | "deep_lukewarm_ocean" => {
                Self::DeepOcean
            }
            "ocean" | "cold_ocean" | "frozen_ocean" | "lukewarm_ocean" | "warm_ocean" => {
                Self::Ocean
            }
            "snowy_plains" | "ice_spikes" | "snowy_taiga" | "snowy_slopes" | "grove" => {
                Self::SnowyPlains
            }
            "frozen_peaks" | "jagged_peaks" => Self::SnowyPeaks,
            "stony_peaks" | "stony_shore" | "windswept_hills" | "windswept_gravelly_hills" => {
                Self::StonyPeaks
            }
            "taiga" | "old_growth_pine_taiga" | "old_growth_spruce_taiga" => Self::Taiga,
            "forest"
            | "flower_forest"
            | "birch_forest"
            | "dark_forest"
            | "pale_garden"
            | "old_growth_birch_forest"
            | "jungle"
            | "sparse_jungle"
            | "bamboo_jungle"
            | "cherry_grove"
            | "windswept_forest"
            | "swamp"
            | "mangrove_swamp" => Self::Forest,
            "lush_caves" => Self::LushCaves,
            "dripstone_caves" => Self::DripstoneCaves,
            "deep_dark" => Self::DeepDark,
            _ => Self::Plains,
        }
    }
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

/// Nearest-neighbor 6D climate biome lookup (legacy coarse fallback).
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

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn overworld_table_covers_more_than_40_biomes() {
        let table = OverworldBiomeTable::overworld();
        let distinct: HashSet<&str> = table.entries.iter().map(|e| e.biome).collect();
        assert!(
            distinct.len() > 40,
            "expected >40 distinct Overworld biomes, got {}",
            distinct.len()
        );
    }

    #[test]
    fn overworld_table_matches_representative_climate_points() {
        let table = OverworldBiomeTable::overworld();
        let pt = |t, h, c, e, d, w| ClimatePoint {
            temperature: t,
            humidity: h,
            continentalness: c,
            erosion: e,
            depth: d,
            weirdness: w,
        };
        assert_eq!(
            table.lookup_name(pt(0.0, 0.0, -1.1, 0.0, 0.0, 0.0)),
            "minecraft:mushroom_fields"
        );
        assert_eq!(
            table.lookup_name(pt(0.0, 0.0, -0.75, 0.0, 0.0, 0.0)),
            "minecraft:deep_ocean"
        );
        assert_eq!(
            table.lookup_name(pt(0.0, 0.0, -0.02, 0.2, 0.0, 0.0)),
            "minecraft:river"
        );
        assert_eq!(
            table.lookup_name(pt(0.0, -0.2, 0.15, 0.2, 0.0, -0.15)),
            "minecraft:plains"
        );
        assert_eq!(
            table.lookup_name(pt(0.75, -0.5, 0.15, 0.2, 0.0, -0.15)),
            "minecraft:desert"
        );
        assert_eq!(
            table.lookup_name(pt(-0.6, 0.0, 0.5, -0.9, 0.0, 0.96)),
            "minecraft:frozen_peaks"
        );
        assert_eq!(
            table.lookup_name(pt(0.0, 0.85, 0.2, 0.2, 0.5, 0.0)),
            "minecraft:lush_caves"
        );
        assert_eq!(
            table.lookup_name(pt(0.0, 0.0, 0.2, -0.6, 1.1, 0.0)),
            "minecraft:deep_dark"
        );
    }

    #[test]
    fn report_table_parses_spans_and_looks_up() {
        let root = serde_json::json!({
            "biomes": [
                {
                    "biome": "minecraft:plains",
                    "parameters": {
                        "temperature": [-1.0, 0.5],
                        "humidity": [-1.0, 1.0],
                        "continentalness": [-1.0, 1.0],
                        "erosion": [-1.0, 1.0],
                        "depth": 0.0,
                        "weirdness": [-1.0, 1.0],
                        "offset": 0.0
                    }
                },
                {
                    "biome": "minecraft:desert",
                    "parameters": {
                        "temperature": [0.55, 1.0],
                        "humidity": [-1.0, 1.0],
                        "continentalness": [0.2, 1.0],
                        "erosion": [-1.0, 1.0],
                        "depth": 0.0,
                        "weirdness": [-1.0, 1.0],
                        "offset": 0.0
                    }
                }
            ]
        });
        let table = OverworldBiomeTable::from_report_json(&root).expect("report table");
        assert_eq!(table.len(), 2);
        let desert = ClimatePoint {
            temperature: 0.8,
            humidity: 0.0,
            continentalness: 0.5,
            erosion: 0.0,
            depth: 0.0,
            weirdness: 0.0,
        };
        assert_eq!(table.lookup_name(desert), "minecraft:desert");
        let plains = ClimatePoint {
            temperature: -0.8,
            ..desert
        };
        assert_eq!(table.lookup_name(plains), "minecraft:plains");
        assert!(OverworldBiomeTable::from_report_json(&serde_json::json!({})).is_err());
    }
}
