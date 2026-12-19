//! Data model for vanilla configured carvers (`worldgen/carver/*.json`).
//!
//! This module parses and models the datapack JSON (carver configuration,
//! value providers and the carving mask), the candidate RNG chain that
//! decides cave and canyon start positions ([`CarverRng`]), and two mask
//! builders built on the same worm walks:
//!
//! * [`vanilla_carver_mask_with_budget`] (Wave 22 follow-up) — the
//!   designated successor path. Starts for **both** carver types come from
//!   [`CarverRng::vanilla_candidate`] (configuration-driven probability
//!   gate, `count` provider and [`HeightProvider`] Y draws, per source
//!   chunk), propagated from a bounded source-chunk neighbourhood
//!   ([`sourced_carver_starts`]) so worms crossing chunk borders stamp
//!   every chunk they reach, identically from any generation order.
//! * [`statistical_worm_mask`] — the earlier gated placeholder, kept
//!   unchanged (pinned hashes in the tests). It is identical to the
//!   vanilla-style builder for a lone cave carver; its canyon starts use
//!   a private stream instead of [`CarverRng`].
//!
//! Default-on decision: **both stay off by default**
//! ([`STATISTICAL_CARVERS_ENABLED_BY_DEFAULT`],
//! [`VANILLA_STYLE_CARVERS_ENABLED_BY_DEFAULT`]). The full budget walks
//! worms from a 9x9-chunk neighbourhood (81 start-chunk draws x
//! [`WORM_STEPS`] ellipsoid stamps per system) and the caller then scans
//! the full 16x384x16 mask, which does not fit the 2.5 ms/chunk budget
//! alongside density evaluation; [`CarverBudget::BOUNDED`] (25 sources x
//! 48 steps) is the measured-cost candidate, with its worst case given
//! by [`worst_case_ellipsoids`]/[`worst_case_cells_set`]. The phase-order
//! slot already exists in `vanilla/mod.rs` (base terrain -> aquifers ->
//! carvers -> features -> structures, gated by
//! `with_statistical_carvers`); flipping that default **and** switching
//! the call site to [`vanilla_carver_mask_with_budget`] is a coordinator
//! change in `mod.rs`, not in this file.
//!
//! Honesty limits (unchanged from Wave 20): the seed chain is still a
//! *candidate* (0/168 traced fixtures matched), worm walks are a
//! statistical model of the vanilla tunnel algorithm rather than a
//! transcription of it, and the bounded source radius clips systems
//! that start beyond it and wander in. Bit-exact vanilla carving still
//! needs the `carver_golden` fixture of spec §8.2/W7.
//!
//! The JSON shapes mirror the 26.3 vanilla datapack under
//! `data/minecraft/worldgen/carver/` and the public Minecraft Wiki
//! "Configured carver" / "Custom world generation" documentation. Unknown
//! fields are ignored, exactly like the vanilla codecs do for extra data.

use serde_json::Value;

use super::random::{LegacyRandom, Xoroshiro128PlusPlus};

/// Horizontal size of a carving mask (one chunk column).
pub const CARVING_MASK_WIDTH: usize = 16;

/// Vertical size of a carving mask (the 384-block Overworld column).
pub const CARVING_MASK_HEIGHT: usize = 384;

/// Strips an optional `minecraft:` namespace from a resource name.
fn bare_name(name: &str) -> &str {
    name.strip_prefix("minecraft:").unwrap_or(name)
}

/// Reads a required numeric field as `f32`.
fn number_field(
    map: &serde_json::Map<String, Value>,
    key: &str,
    kind: &str,
) -> Result<f32, String> {
    map.get(key)
        .and_then(Value::as_f64)
        .map(|value| value as f32)
        .ok_or_else(|| format!("'{kind}' is missing numeric '{key}'"))
}

/// Reads a required integer field as `i32`.
fn int_field(map: &serde_json::Map<String, Value>, key: &str, kind: &str) -> Result<i32, String> {
    map.get(key)
        .and_then(Value::as_i64)
        .and_then(|value| i32::try_from(value).ok())
        .ok_or_else(|| format!("'{kind}' is missing integer '{key}'"))
}

/// One configured carver, discriminated by its `type` field.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfiguredCarver {
    /// `minecraft:cave` - tunnels, rooms and cheese caverns.
    Cave(CaveCarverConfig),
    /// `minecraft:canyon` - long ravines.
    Canyon(CanyonCarverConfig),
}

/// `minecraft:cave` carver configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct CaveCarverConfig {
    /// Chance (`0..1`) that a candidate starting point is carved.
    pub probability: f32,
    /// Vertical range in which the carver may start.
    pub y: HeightProvider,
    /// Fluid level above which carved space is filled with lava.
    ///
    /// `None` when the JSON omits it; the 26.3 vanilla carver files do.
    pub lava_level: Option<HeightProvider>,
    /// Number of cave systems started per chunk.
    pub count: IntProvider,
    /// Floor level as a fraction of the cave radius (`-1..1`).
    pub floor_level: FloatProvider,
    /// Horizontal radius multiplier.
    pub horizontal_radius_multiplier: FloatProvider,
    /// Vertical radius multiplier.
    pub vertical_radius_multiplier: FloatProvider,
    /// Vertical radius multiplier for room (cheese) caves.
    pub room_vertical_radius_multiplier: FloatProvider,
    /// Tunnel thickness multiplier.
    pub thickness: FloatProvider,
    /// Whether thickness is biased by the "weirdness" noise.
    pub weird_thickness_bias: bool,
    /// Extra vertical-radius multiplier at the tunnel start
    /// (`start_vertical_radius_multiplier`, present in `nether_cave.json`).
    pub start_vertical_radius_multiplier: Option<FloatProvider>,
}

/// `minecraft:canyon` carver configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct CanyonCarverConfig {
    /// Chance (`0..1`) that a candidate starting point is carved.
    pub probability: f32,
    /// Vertical range in which the carver may start.
    pub y: HeightProvider,
    /// Fluid level above which carved space is filled with lava.
    ///
    /// `None` when the JSON omits it; the 26.3 vanilla carver files do.
    pub lava_level: Option<HeightProvider>,
    /// Shape parameters of the ravine.
    pub shape: CanyonShapeConfig,
    /// Vertical rotation, in blocks per block walked.
    ///
    /// 26.3 places this next to `shape`, not inside it.
    pub vertical_rotation: Option<FloatProvider>,
}

/// Shape parameters of a canyon (`shape` in the carver JSON).
#[derive(Debug, Clone, PartialEq)]
pub struct CanyonShapeConfig {
    /// Distance factor between successive ravine slices.
    pub distance_factor: FloatProvider,
    /// Horizontal radius factor.
    pub horizontal_radius_factor: FloatProvider,
    /// Thickness multiplier.
    pub thickness: FloatProvider,
    /// Vertical radius factor for the ravine center.
    pub vertical_radius_center_factor: f32,
    /// Default vertical radius factor.
    pub vertical_radius_default_factor: f32,
    /// Width smoothness (number of smoothing steps).
    pub width_smoothness: i32,
    /// Vertical scale of the ravine.
    pub y_scale: f32,
}

/// Float value provider (`constant`, `uniform`, `trapezoid`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FloatProvider {
    /// `{"type": "minecraft:constant", "value": v}` or a bare number.
    Constant(f32),
    /// `{"type": "minecraft:uniform", "min_inclusive": a, "max_exclusive": b}`.
    Uniform {
        /// Inclusive lower bound.
        min_inclusive: f32,
        /// Exclusive upper bound.
        max_exclusive: f32,
    },
    /// `{"type": "minecraft:trapezoid", "min": a, "max": b, "plateau": p}`.
    Trapezoid {
        /// Lower bound.
        min: f32,
        /// Upper bound.
        max: f32,
        /// Width of the flat top of the distribution.
        plateau: f32,
    },
}

impl FloatProvider {
    /// Parses a float provider, accepting the bare-number constant shorthand.
    pub fn parse(json: &Value) -> Result<Self, String> {
        match json {
            Value::Number(number) => number
                .as_f64()
                .map(|value| Self::Constant(value as f32))
                .ok_or_else(|| format!("invalid float provider number '{number}'")),
            Value::Object(map) => {
                let kind = map
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or("float provider object without 'type'")?;
                match bare_name(kind) {
                    "constant" => Ok(Self::Constant(number_field(map, "value", "constant")?)),
                    "uniform" => Ok(Self::Uniform {
                        min_inclusive: number_field(map, "min_inclusive", "uniform")?,
                        max_exclusive: number_field(map, "max_exclusive", "uniform")?,
                    }),
                    "trapezoid" => Ok(Self::Trapezoid {
                        min: number_field(map, "min", "trapezoid")?,
                        max: number_field(map, "max", "trapezoid")?,
                        plateau: number_field(map, "plateau", "trapezoid")?,
                    }),
                    other => Err(format!(
                        "unsupported float provider type 'minecraft:{other}' (expected constant, uniform or trapezoid)"
                    )),
                }
            }
            other => Err(format!(
                "float provider must be a number or an object, got '{other}'"
            )),
        }
    }

    /// Least value this provider can sample.
    #[must_use]
    pub fn minimum(&self) -> f32 {
        match *self {
            Self::Constant(value) => value,
            Self::Uniform { min_inclusive, .. } => min_inclusive,
            Self::Trapezoid { min, .. } => min,
        }
    }

    /// Greatest value this provider can sample (the exclusive bound for
    /// `uniform`, used as a supremum in worst-case budgets).
    #[must_use]
    pub fn maximum(&self) -> f32 {
        match *self {
            Self::Constant(value) => value,
            Self::Uniform { max_exclusive, .. } => max_exclusive,
            Self::Trapezoid { max, .. } => max,
        }
    }

    /// Samples a value from `rng`, always inside the provider's bounds.
    pub fn sample(&self, rng: &mut Xoroshiro128PlusPlus) -> f32 {
        self.sample_with(rng)
    }

    /// Samples a value from any [`CarverDraws`] RNG, always inside the
    /// provider's bounds.
    pub fn sample_with<D: CarverDraws>(&self, rng: &mut D) -> f32 {
        match *self {
            Self::Constant(value) => value,
            Self::Uniform {
                min_inclusive,
                max_exclusive,
            } => {
                if max_exclusive <= min_inclusive {
                    min_inclusive
                } else {
                    min_inclusive + rng.next_float() * (max_exclusive - min_inclusive)
                }
            }
            Self::Trapezoid { min, max, plateau } => {
                if max <= min {
                    return min;
                }
                // A trapezoid is the sum of two uniforms: their widths add up
                // to `max - min` and differ by the plateau width, which gives
                // a flat top of exactly `plateau` between two linear slopes.
                let width = max - min;
                let plateau = plateau.clamp(0.0, width);
                let a = (width + plateau) * 0.5;
                let b = width - a;
                min + rng.next_float() * a + rng.next_float() * b
            }
        }
    }
}

/// Integer value provider (`constant`, `uniform`, `very_biased_to_bottom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntProvider {
    /// `{"type": "minecraft:constant", "value": v}` or a bare integer.
    Constant(i32),
    /// `{"type": "minecraft:uniform", "min_inclusive": a, "max_inclusive": b}`.
    Uniform {
        /// Inclusive lower bound.
        min_inclusive: i32,
        /// Inclusive upper bound.
        max_inclusive: i32,
    },
    /// `{"type": "minecraft:very_biased_to_bottom", "min_inclusive": a, "max_inclusive": b}`.
    VeryBiasedToBottom {
        /// Inclusive lower bound.
        min_inclusive: i32,
        /// Inclusive upper bound.
        max_inclusive: i32,
    },
}

impl IntProvider {
    /// Parses an int provider, accepting the bare-integer constant shorthand.
    pub fn parse(json: &Value) -> Result<Self, String> {
        match json {
            Value::Number(number) => number
                .as_i64()
                .and_then(|value| i32::try_from(value).ok())
                .map(Self::Constant)
                .ok_or_else(|| format!("invalid int provider number '{number}'")),
            Value::Object(map) => {
                let kind = map
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or("int provider object without 'type'")?;
                match bare_name(kind) {
                    "constant" => Ok(Self::Constant(int_field(map, "value", "constant")?)),
                    "uniform" => Ok(Self::Uniform {
                        min_inclusive: int_field(map, "min_inclusive", "uniform")?,
                        max_inclusive: int_field(map, "max_inclusive", "uniform")?,
                    }),
                    "very_biased_to_bottom" => Ok(Self::VeryBiasedToBottom {
                        min_inclusive: int_field(map, "min_inclusive", "very_biased_to_bottom")?,
                        max_inclusive: int_field(map, "max_inclusive", "very_biased_to_bottom")?,
                    }),
                    other => Err(format!(
                        "unsupported int provider type 'minecraft:{other}' (expected constant, uniform or very_biased_to_bottom)"
                    )),
                }
            }
            other => Err(format!(
                "int provider must be a number or an object, got '{other}'"
            )),
        }
    }

    /// Least value this provider can sample.
    #[must_use]
    pub fn minimum(&self) -> i32 {
        match *self {
            Self::Constant(value) => value,
            Self::Uniform { min_inclusive, .. }
            | Self::VeryBiasedToBottom { min_inclusive, .. } => min_inclusive,
        }
    }

    /// Greatest value this provider can sample.
    #[must_use]
    pub fn maximum(&self) -> i32 {
        match *self {
            Self::Constant(value) => value,
            Self::Uniform { max_inclusive, .. }
            | Self::VeryBiasedToBottom { max_inclusive, .. } => max_inclusive,
        }
    }

    /// Samples a value from `rng`, always inside the provider's bounds.
    pub fn sample(&self, rng: &mut Xoroshiro128PlusPlus) -> i32 {
        self.sample_with(rng)
    }

    /// Samples a value from any [`CarverDraws`] RNG, always inside the
    /// provider's bounds.
    pub fn sample_with<D: CarverDraws>(&self, rng: &mut D) -> i32 {
        match *self {
            Self::Constant(value) => value,
            Self::Uniform {
                min_inclusive,
                max_inclusive,
            } => {
                if max_inclusive <= min_inclusive {
                    min_inclusive
                } else {
                    let span = (max_inclusive - min_inclusive) as u32;
                    min_inclusive + rng.next_bounded(span.saturating_add(1)) as i32
                }
            }
            Self::VeryBiasedToBottom {
                min_inclusive,
                max_inclusive,
            } => {
                if max_inclusive <= min_inclusive {
                    min_inclusive
                } else {
                    // Two nested bounded draws, like the vanilla
                    // very-biased-to-bottom distribution: small values dominate.
                    let span = (max_inclusive - min_inclusive) as u32;
                    let bias = rng.next_bounded(span.saturating_add(1));
                    min_inclusive + rng.next_bounded(bias.saturating_add(1)) as i32
                }
            }
        }
    }
}

/// A Y anchor (`absolute`, `above_bottom`, `below_top`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalAnchor {
    /// Absolute world Y.
    Absolute(i32),
    /// Offset from the bottom of the world (`min_y`).
    AboveBottom(i32),
    /// Offset below the top block of the world (`0` is the topmost block).
    BelowTop(i32),
}

impl VerticalAnchor {
    /// Resolves the anchor against a world column of `height` blocks starting
    /// at `min_y`.
    #[must_use]
    pub fn resolve(self, min_y: i32, height: i32) -> i32 {
        match self {
            Self::Absolute(y) => y,
            Self::AboveBottom(offset) => min_y + offset,
            Self::BelowTop(offset) => min_y + height - 1 - offset,
        }
    }
}

/// Parses a vertical anchor object (or a bare integer meaning `absolute`).
pub fn parse_vertical_anchor(json: &Value) -> Result<VerticalAnchor, String> {
    match json {
        Value::Number(number) => number
            .as_i64()
            .and_then(|value| i32::try_from(value).ok())
            .map(VerticalAnchor::Absolute)
            .ok_or_else(|| format!("invalid vertical anchor number '{number}'")),
        Value::Object(map) => {
            for (key, anchor) in [
                (
                    "absolute",
                    VerticalAnchor::Absolute as fn(i32) -> VerticalAnchor,
                ),
                (
                    "above_bottom",
                    VerticalAnchor::AboveBottom as fn(i32) -> VerticalAnchor,
                ),
                (
                    "below_top",
                    VerticalAnchor::BelowTop as fn(i32) -> VerticalAnchor,
                ),
            ] {
                if let Some(offset) = map.get(key) {
                    let offset = offset
                        .as_i64()
                        .and_then(|value| i32::try_from(value).ok())
                        .ok_or_else(|| format!("vertical anchor '{key}' must be an integer"))?;
                    return Ok(anchor(offset));
                }
            }
            Err("vertical anchor needs one of 'absolute', 'above_bottom' or 'below_top'".to_owned())
        }
        other => Err(format!(
            "vertical anchor must be an integer or an object, got '{other}'"
        )),
    }
}

/// Height distribution of a carver starting position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeightProvider {
    /// `{"type": "minecraft:constant", "value": <anchor>}`.
    Constant(VerticalAnchor),
    /// `{"type": "minecraft:uniform", "min_inclusive": <anchor>, "max_inclusive": <anchor>}`.
    Uniform {
        /// Inclusive minimum anchor.
        min_inclusive: VerticalAnchor,
        /// Inclusive maximum anchor.
        max_inclusive: VerticalAnchor,
    },
    /// `{"type": "minecraft:trapezoid", "min_inclusive": <anchor>, "max_inclusive": <anchor>, "plateau": n}`.
    Trapezoid {
        /// Inclusive minimum anchor.
        min_inclusive: VerticalAnchor,
        /// Inclusive maximum anchor.
        max_inclusive: VerticalAnchor,
        /// Width of the flat top of the distribution.
        plateau: i32,
    },
}

impl HeightProvider {
    /// Parses a height provider object.
    pub fn parse(json: &Value) -> Result<Self, String> {
        let Value::Object(map) = json else {
            return Err(format!("height provider must be an object, got '{json}'"));
        };
        let kind = map
            .get("type")
            .and_then(Value::as_str)
            .ok_or("height provider object without 'type'")?;
        match bare_name(kind) {
            "constant" => Ok(Self::Constant(parse_vertical_anchor(
                map.get("value").ok_or("'constant' is missing 'value'")?,
            )?)),
            "uniform" => Ok(Self::Uniform {
                min_inclusive: parse_vertical_anchor(
                    map.get("min_inclusive")
                        .ok_or("'uniform' is missing 'min_inclusive'")?,
                )?,
                max_inclusive: parse_vertical_anchor(
                    map.get("max_inclusive")
                        .ok_or("'uniform' is missing 'max_inclusive'")?,
                )?,
            }),
            "trapezoid" => Ok(Self::Trapezoid {
                min_inclusive: parse_vertical_anchor(
                    map.get("min_inclusive")
                        .ok_or("'trapezoid' is missing 'min_inclusive'")?,
                )?,
                max_inclusive: parse_vertical_anchor(
                    map.get("max_inclusive")
                        .ok_or("'trapezoid' is missing 'max_inclusive'")?,
                )?,
                plateau: map
                    .get("plateau")
                    .and_then(Value::as_i64)
                    .and_then(|value| i32::try_from(value).ok())
                    .unwrap_or(0),
            }),
            other => Err(format!(
                "unsupported height provider type 'minecraft:{other}' (expected constant, uniform or trapezoid)"
            )),
        }
    }

    /// Samples a Y from `rng` for a world column of `height` blocks starting
    /// at `min_y`, always inside the provider's bounds.
    pub fn sample(&self, rng: &mut Xoroshiro128PlusPlus, min_y: i32, height: i32) -> i32 {
        self.sample_with(rng, min_y, height)
    }

    /// Samples a Y from any [`CarverDraws`] RNG for a world column of `height`
    /// blocks starting at `min_y`, always inside the provider's bounds.
    pub fn sample_with<D: CarverDraws>(&self, rng: &mut D, min_y: i32, height: i32) -> i32 {
        match *self {
            Self::Constant(anchor) => anchor.resolve(min_y, height),
            Self::Uniform {
                min_inclusive,
                max_inclusive,
            } => {
                let min = min_inclusive.resolve(min_y, height);
                let max = max_inclusive.resolve(min_y, height);
                if max <= min {
                    min
                } else {
                    let span = (max - min) as u32;
                    min + rng.next_bounded(span.saturating_add(1)) as i32
                }
            }
            Self::Trapezoid {
                min_inclusive,
                max_inclusive,
                plateau,
            } => {
                let min = min_inclusive.resolve(min_y, height);
                let max = max_inclusive.resolve(min_y, height);
                if max <= min {
                    return min;
                }
                // Same two-uniform construction as the float trapezoid, in
                // integer steps: widths add up to the span and differ by the
                // plateau width.
                let span = max - min;
                let plateau = plateau.clamp(0, span);
                let a = (span + plateau) / 2;
                let b = span - a;
                min + rng.next_bounded(a as u32 + 1) as i32 + rng.next_bounded(b as u32 + 1) as i32
            }
        }
    }
}

/// Parses one configured carver JSON (`worldgen/carver/*.json`).
///
/// `type` must be `minecraft:cave` or `minecraft:canyon`; any other type is
/// rejected with an error naming it (the vanilla datapack only ships those
/// two).
pub fn parse_configured_carver(json: &Value) -> Result<ConfiguredCarver, String> {
    let carver_type = json
        .get("type")
        .and_then(Value::as_str)
        .ok_or("configured carver is missing a string 'type'")?;
    match bare_name(carver_type) {
        "cave" => parse_cave(json).map(ConfiguredCarver::Cave),
        "canyon" => parse_canyon(json).map(ConfiguredCarver::Canyon),
        other => Err(format!(
            "unknown configured carver type 'minecraft:{other}' (expected minecraft:cave or minecraft:canyon)"
        )),
    }
}

/// Parses the shared `probability`/`y`/`lava_level` fields.
fn parse_shared(
    map: &serde_json::Map<String, Value>,
) -> Result<(f32, HeightProvider, Option<HeightProvider>), String> {
    let probability = number_field(map, "probability", "carver")?;
    let y = HeightProvider::parse(map.get("y").ok_or("carver is missing 'y'")?)?;
    let lava_level = map
        .get("lava_level")
        .map(HeightProvider::parse)
        .transpose()?;
    Ok((probability, y, lava_level))
}

/// Parses a `minecraft:cave` carver.
fn parse_cave(json: &Value) -> Result<CaveCarverConfig, String> {
    let map = json
        .as_object()
        .ok_or("cave carver must be a JSON object")?;
    let (probability, y, lava_level) = parse_shared(map)?;
    let provider = |key: &str| -> Result<FloatProvider, String> {
        FloatProvider::parse(
            map.get(key)
                .ok_or_else(|| format!("cave carver is missing '{key}'"))?,
        )
    };
    Ok(CaveCarverConfig {
        probability,
        y,
        lava_level,
        count: IntProvider::parse(map.get("count").ok_or("cave carver is missing 'count'")?)?,
        floor_level: provider("floor_level")?,
        horizontal_radius_multiplier: provider("horizontal_radius_multiplier")?,
        vertical_radius_multiplier: provider("vertical_radius_multiplier")?,
        room_vertical_radius_multiplier: provider("room_vertical_radius_multiplier")?,
        thickness: provider("thickness")?,
        // Absent in `nether_cave.json`, so it defaults to `false`.
        weird_thickness_bias: map
            .get("weird_thickness_bias")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        start_vertical_radius_multiplier: map
            .get("start_vertical_radius_multiplier")
            .map(FloatProvider::parse)
            .transpose()?,
    })
}

/// Parses a `minecraft:canyon` carver.
fn parse_canyon(json: &Value) -> Result<CanyonCarverConfig, String> {
    let map = json
        .as_object()
        .ok_or("canyon carver must be a JSON object")?;
    let (probability, y, lava_level) = parse_shared(map)?;
    let shape_json = map.get("shape").ok_or("canyon carver is missing 'shape'")?;
    let shape_map = shape_json
        .as_object()
        .ok_or("canyon 'shape' must be an object")?;
    let shape = CanyonShapeConfig {
        distance_factor: FloatProvider::parse(
            shape_map
                .get("distance_factor")
                .ok_or("canyon shape is missing 'distance_factor'")?,
        )?,
        horizontal_radius_factor: FloatProvider::parse(
            shape_map
                .get("horizontal_radius_factor")
                .ok_or("canyon shape is missing 'horizontal_radius_factor'")?,
        )?,
        thickness: FloatProvider::parse(
            shape_map
                .get("thickness")
                .ok_or("canyon shape is missing 'thickness'")?,
        )?,
        vertical_radius_center_factor: number_field(
            shape_map,
            "vertical_radius_center_factor",
            "canyon shape",
        )?,
        vertical_radius_default_factor: number_field(
            shape_map,
            "vertical_radius_default_factor",
            "canyon shape",
        )?,
        width_smoothness: int_field(shape_map, "width_smoothness", "canyon shape")?,
        y_scale: number_field(shape_map, "y_scale", "canyon shape")?,
    };
    Ok(CanyonCarverConfig {
        probability,
        y,
        lava_level,
        shape,
        vertical_rotation: map
            .get("vertical_rotation")
            .map(FloatProvider::parse)
            .transpose()?,
    })
}

/// Bitset over one chunk column (`16 x 384 x 16`) marking carved positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarvingMask {
    words: Box<[u64]>,
}

/// Number of bits in a carving mask.
const MASK_BITS: usize = CARVING_MASK_WIDTH * CARVING_MASK_HEIGHT * CARVING_MASK_WIDTH;

/// Number of 64-bit words in a carving mask.
const MASK_WORDS: usize = MASK_BITS / 64;

impl CarvingMask {
    /// Creates an empty mask with every position clear.
    #[must_use]
    pub fn new() -> Self {
        Self {
            words: vec![0; MASK_WORDS].into_boxed_slice(),
        }
    }

    /// Bit index of the local position `(x, y, z)`.
    ///
    /// The layout is `x + 16 * (z + 16 * y)`, so `y` is the slowest axis.
    ///
    /// # Panics
    ///
    /// Panics when a coordinate is out of the `16 x 384 x 16` column.
    fn index(x: usize, y: usize, z: usize) -> usize {
        assert!(
            x < CARVING_MASK_WIDTH && y < CARVING_MASK_HEIGHT && z < CARVING_MASK_WIDTH,
            "carving mask position ({x}, {y}, {z}) is outside the 16x384x16 column"
        );
        x + CARVING_MASK_WIDTH * (z + CARVING_MASK_WIDTH * y)
    }

    /// Sets the bit at the local position `(x, y, z)`.
    ///
    /// # Panics
    ///
    /// Panics when a coordinate is out of the `16 x 384 x 16` column.
    pub fn set(&mut self, x: usize, y: usize, z: usize) {
        let index = Self::index(x, y, z);
        self.words[index / 64] |= 1 << (index % 64);
    }

    /// Clears the bit at the local position `(x, y, z)` (mask filters such
    /// as top-material and aquifer-barrier protection).
    ///
    /// # Panics
    ///
    /// Panics when a coordinate is out of the `16 x 384 x 16` column.
    pub fn clear(&mut self, x: usize, y: usize, z: usize) {
        let index = Self::index(x, y, z);
        self.words[index / 64] &= !(1 << (index % 64));
    }

    /// Returns whether the local position `(x, y, z)` is set.
    ///
    /// # Panics
    ///
    /// Panics when a coordinate is out of the `16 x 384 x 16` column.
    #[must_use]
    pub fn get(&self, x: usize, y: usize, z: usize) -> bool {
        let index = Self::index(x, y, z);
        self.words[index / 64] & (1 << (index % 64)) != 0
    }

    /// Bitwise union with `other` (combining split cave/canyon masks).
    pub fn union_with(&mut self, other: &Self) {
        for (word, other_word) in self.words.iter_mut().zip(other.words.iter()) {
            *word |= *other_word;
        }
    }

    /// Number of set positions.
    #[must_use]
    pub fn count(&self) -> usize {
        self.words
            .iter()
            .map(|word| word.count_ones() as usize)
            .sum()
    }
}

impl Default for CarvingMask {
    fn default() -> Self {
        Self::new()
    }
}

/// Random draws shared by the carver RNG candidates.
///
/// The legacy chain uses `java.util.Random` draws and the modern chain uses
/// `Xoroshiro128++` draws; both expose the same bounded-integer and float
/// operations to the carver model, so the start-position logic is written once
/// against this trait.
pub trait CarverDraws {
    /// Uniform integer in `0..bound` (`0` when `bound <= 1`).
    fn next_bounded(&mut self, bound: u32) -> u32;
    /// Uniform float in `[0.0, 1.0)`.
    fn next_float(&mut self) -> f32;
}

impl CarverDraws for Xoroshiro128PlusPlus {
    fn next_bounded(&mut self, bound: u32) -> u32 {
        self.next_int_bounded(bound)
    }

    fn next_float(&mut self) -> f32 {
        Self::next_float(self)
    }
}

impl CarverDraws for LegacyRandom {
    /// `java.util.Random.nextInt(bound)` (rejection loop over 31-bit draws).
    fn next_bounded(&mut self, bound: u32) -> u32 {
        if bound <= 1 {
            return 0;
        }
        let mut r = self.next_bits(31) as u32;
        let m = bound - 1;
        if bound & m == 0 {
            return ((u64::from(bound) * u64::from(r)) >> 31) as u32;
        }
        let mut u = r;
        loop {
            r = u % bound;
            // Java: `u - (r = u % bound) + m < 0` keeps the draw.
            if u.wrapping_sub(r).wrapping_add(m) as i32 >= 0 {
                return r;
            }
            u = self.next_bits(31) as u32;
        }
    }

    /// `java.util.Random.nextFloat()`: 24 random bits over `2^24`.
    fn next_float(&mut self) -> f32 {
        self.next_bits(24) as f32 / (1_u32 << 24) as f32
    }
}

/// A carver starting position in world block coordinates.
///
/// This is the centre of the first carved ellipsoid of a cave system: the
/// position vanilla draws from the chunk's carver RNG before walking the
/// tunnel. The rest of the tunnel is not modelled here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CarverStart {
    /// World X.
    pub x: i32,
    /// World Y.
    pub y: i32,
    /// World Z.
    pub z: i32,
}

/// Order in which a cave start's coordinates are drawn from the carver RNG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartDrawOrder {
    /// `x`, then `y`, then `z` (the order of the pre-1.18 cave generator and of
    /// the stage-2 probe plan).
    #[default]
    Xyz,
    /// `x`, then `z`, then `y`.
    Xzy,
}

/// Where the `probability` gate of a configured carver is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GatePlacement {
    /// One gate before the `count` loop: a failing gate draws nothing else.
    #[default]
    BeforeCount,
    /// One gate per start, before that start's position draws.
    PerStart,
    /// The `count` is drawn first, then one gate decides whether its starts
    /// are drawn.
    AfterCount,
}

/// X multiplier of the classic large-feature chunk-seed formula
/// (`java.util.Random` chunk seeds used by structure and feature placement).
pub const LEGACY_CHUNK_SEED_X: i64 = 341_873_128_712;

/// Z multiplier of the classic large-feature chunk-seed formula.
pub const LEGACY_CHUNK_SEED_Z: i64 = 132_897_987_541;

/// Side length (in chunks) of the seed region used by the stride-4 chains.
pub const SEED_REGION_CHUNKS: i32 = 4;

/// Candidate seed-derivation chains for the per-chunk carver RNG.
///
/// None of these is confirmed against vanilla. They are the documented
/// hypotheses the stage-2 tracer compares against the baseline world, so a
/// failed chain can be corrected without touching the start-position model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CarverSeedChain {
    /// One [`LegacyRandom`] per 4x4 chunk "seed region", consumed
    /// sequentially by the 16 chunks of the region in row-major order
    /// (`z` outer, `x` inner).
    #[default]
    SeedChunkStride4Rows,
    /// Like [`Self::SeedChunkStride4Rows`] but column-major (`x` outer,
    /// `z` inner).
    SeedChunkStride4Columns,
    /// One [`LegacyRandom`] per chunk, seeded with the classic large-feature
    /// formula `worldSeed + chunkX * 341873128712 + chunkZ * 132897987541`.
    PerChunkLargeFeature,
    /// One [`LegacyRandom`] per chunk, seeded with
    /// `worldSeed ^ ChunkPos.toLong(chunkX, chunkZ)`.
    PerChunkXorPosition,
    /// One [`Xoroshiro128PlusPlus`] per chunk from the positional factory
    /// `from_seed(worldSeed).fork_positional_factory().fork_positional(cx, 0, cz)`.
    XoroshiroPositional,
    /// One [`Xoroshiro128PlusPlus`] per 4x4 chunk seed region
    /// (`fork_positional(regionX, 0, regionZ)`), consumed sequentially by the
    /// 16 chunks of the region in row-major order.
    SeedChunkXoroshiro,
    /// One [`LegacyRandom`] per 4x4 chunk seed region; every chunk of the
    /// region gets a fresh `LegacyRandom` seeded with the region stream's next
    /// `nextLong()`, in row-major order.
    SeedChunkFork,
}

/// Pluggable model of the RNG that decides cave starts for one chunk.
///
/// The model is deliberately small and parameterised:
///
/// 1. Derive a random stream from the world seed and chunk coordinates
///    according to [`CarverSeedChain`].
/// 2. Draw `nextFloat() < probability` (see [`GatePlacement`]).
/// 3. Draw the carver's `count` from its [`IntProvider`].
/// 4. For every count, draw `x = nextInt(16)`, `y` from the [`HeightProvider`]
///    and `z = nextInt(16)` in [`StartDrawOrder`].
///
/// Both `minecraft:cave` and `minecraft:canyon` carvers are modelled.
/// Canyons have no `count` field, so their attempt is a single
/// probability gate followed by one start draw ([`GatePlacement`] does
/// not apply to them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CarverRng {
    world_seed: i64,
    chain: CarverSeedChain,
    draw_order: StartDrawOrder,
    gate: GatePlacement,
    carver_salt: i64,
}

impl CarverRng {
    /// Creates the default candidate chain for `world_seed`.
    #[must_use]
    pub fn new(world_seed: i64) -> Self {
        Self {
            world_seed,
            ..Self::default()
        }
    }

    /// The vanilla-candidate chain used by [`vanilla_carver_mask_with_budget`]:
    /// the best current hypothesis ([`CarverSeedChain::SeedChunkStride4Rows`],
    /// [`StartDrawOrder::Xyz`], [`GatePlacement::BeforeCount`]). Still
    /// *unconfirmed* against vanilla (0/168 traced fixtures matched), so
    /// starts have the right distributions at candidate positions — this
    /// constructor only names the designated default, it does not claim
    /// bit-exactness.
    #[must_use]
    pub fn vanilla_candidate(world_seed: i64) -> Self {
        Self::new(world_seed)
            .with_chain(CarverSeedChain::SeedChunkStride4Rows)
            .with_draw_order(StartDrawOrder::Xyz)
            .with_gate(GatePlacement::BeforeCount)
    }

    /// Replaces the seed-derivation chain.
    #[must_use]
    pub fn with_chain(mut self, chain: CarverSeedChain) -> Self {
        self.chain = chain;
        self
    }

    /// Replaces the start draw order.
    #[must_use]
    pub fn with_draw_order(mut self, draw_order: StartDrawOrder) -> Self {
        self.draw_order = draw_order;
        self
    }

    /// Replaces the gate placement.
    #[must_use]
    pub fn with_gate(mut self, gate: GatePlacement) -> Self {
        self.gate = gate;
        self
    }

    /// Adds a per-carver salt to the seed (the carver's index in the biome's
    /// carver list is the natural candidate).
    #[must_use]
    pub fn with_carver_salt(mut self, carver_salt: i64) -> Self {
        self.carver_salt = carver_salt;
        self
    }

    /// Seed of the 4x4 seed region `(region_x, region_z)`.
    fn region_seed(&self, region_x: i32, region_z: i32) -> i64 {
        self.world_seed
            .wrapping_add(i64::from(region_x).wrapping_mul(LEGACY_CHUNK_SEED_X))
            .wrapping_add(i64::from(region_z).wrapping_mul(LEGACY_CHUNK_SEED_Z))
            .wrapping_add(self.carver_salt)
    }

    /// Seed of one chunk for the per-chunk legacy chains.
    fn chunk_seed(&self, chunk_x: i32, chunk_z: i32) -> i64 {
        match self.chain {
            CarverSeedChain::PerChunkXorPosition => {
                let packed = (i64::from(chunk_x) & 0xFFFF_FFFF) | (i64::from(chunk_z) << 32);
                self.world_seed ^ packed ^ self.carver_salt
            }
            _ => self
                .world_seed
                .wrapping_add(i64::from(chunk_x).wrapping_mul(LEGACY_CHUNK_SEED_X))
                .wrapping_add(i64::from(chunk_z).wrapping_mul(LEGACY_CHUNK_SEED_Z))
                .wrapping_add(self.carver_salt),
        }
    }

    /// Predicted starts of chunk `(chunk_x, chunk_z)` for one configured
    /// carver: `count` provider starts for a cave ([`GatePlacement`]
    /// applied), or at most one start for a canyon (single probability
    /// gate, no `count` field in the vanilla schema).
    ///
    /// `min_y` and `height` are the world column bounds the [`HeightProvider`]
    /// resolves its anchors against (`-64` and `384` for the Overworld).
    #[must_use]
    pub fn starts(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        carver: &ConfiguredCarver,
        min_y: i32,
        height: i32,
    ) -> Vec<CarverStart> {
        let mut starts = Vec::new();
        match self.chain {
            CarverSeedChain::SeedChunkStride4Rows
            | CarverSeedChain::SeedChunkStride4Columns
            | CarverSeedChain::SeedChunkXoroshiro
            | CarverSeedChain::SeedChunkFork => {
                let region_x = chunk_x.div_euclid(SEED_REGION_CHUNKS);
                let region_z = chunk_z.div_euclid(SEED_REGION_CHUNKS);
                let columns_first = self.chain == CarverSeedChain::SeedChunkStride4Columns;
                if self.chain == CarverSeedChain::SeedChunkXoroshiro {
                    let mut factory = Xoroshiro128PlusPlus::from_seed(
                        self.world_seed.wrapping_add(self.carver_salt),
                    )
                    .fork_positional_factory();
                    let mut rng = factory.fork_positional(region_x, 0, region_z);
                    self.walk_region(
                        &mut rng,
                        region_x,
                        region_z,
                        columns_first,
                        chunk_x,
                        chunk_z,
                        carver,
                        min_y,
                        height,
                        &mut starts,
                    );
                } else if self.chain == CarverSeedChain::SeedChunkFork {
                    let mut region_rng =
                        LegacyRandom::from_seed(self.region_seed(region_x, region_z));
                    for index in 0..SEED_REGION_CHUNKS * SEED_REGION_CHUNKS {
                        let (cx, cz) = region_chunk(region_x, region_z, index, columns_first);
                        let chunk_seed = next_legacy_long(&mut region_rng);
                        let mut rng = LegacyRandom::from_seed(chunk_seed);
                        let mut chunk_starts = Vec::new();
                        self.attempt(&mut rng, cx, cz, carver, min_y, height, &mut chunk_starts);
                        if cx == chunk_x && cz == chunk_z {
                            starts = chunk_starts;
                        }
                    }
                } else {
                    let mut rng = LegacyRandom::from_seed(self.region_seed(region_x, region_z));
                    self.walk_region(
                        &mut rng,
                        region_x,
                        region_z,
                        columns_first,
                        chunk_x,
                        chunk_z,
                        carver,
                        min_y,
                        height,
                        &mut starts,
                    );
                }
            }
            CarverSeedChain::PerChunkLargeFeature | CarverSeedChain::PerChunkXorPosition => {
                let mut rng = LegacyRandom::from_seed(self.chunk_seed(chunk_x, chunk_z));
                self.attempt(
                    &mut rng,
                    chunk_x,
                    chunk_z,
                    carver,
                    min_y,
                    height,
                    &mut starts,
                );
            }
            CarverSeedChain::XoroshiroPositional => {
                let mut factory =
                    Xoroshiro128PlusPlus::from_seed(self.world_seed.wrapping_add(self.carver_salt))
                        .fork_positional_factory();
                let mut rng = factory.fork_positional(chunk_x, 0, chunk_z);
                self.attempt(
                    &mut rng,
                    chunk_x,
                    chunk_z,
                    carver,
                    min_y,
                    height,
                    &mut starts,
                );
            }
        }
        starts
    }

    /// Replays a whole seed region on `rng`, keeping only the target chunk's
    /// starts.
    #[allow(clippy::too_many_arguments)]
    fn walk_region<D: CarverDraws>(
        &self,
        rng: &mut D,
        region_x: i32,
        region_z: i32,
        columns_first: bool,
        target_x: i32,
        target_z: i32,
        carver: &ConfiguredCarver,
        min_y: i32,
        height: i32,
        out: &mut Vec<CarverStart>,
    ) {
        for index in 0..SEED_REGION_CHUNKS * SEED_REGION_CHUNKS {
            let (cx, cz) = region_chunk(region_x, region_z, index, columns_first);
            let mut chunk_starts = Vec::new();
            self.attempt(rng, cx, cz, carver, min_y, height, &mut chunk_starts);
            if cx == target_x && cz == target_z {
                *out = chunk_starts;
            }
        }
    }

    /// Runs one configured-carver attempt on `rng`, appending starts to `out`.
    #[allow(clippy::too_many_arguments)]
    fn attempt<D: CarverDraws>(
        &self,
        rng: &mut D,
        chunk_x: i32,
        chunk_z: i32,
        carver: &ConfiguredCarver,
        min_y: i32,
        height: i32,
        out: &mut Vec<CarverStart>,
    ) {
        match carver {
            ConfiguredCarver::Cave(cave) => match self.gate {
                GatePlacement::BeforeCount => {
                    if rng.next_float() < cave.probability {
                        let count = cave.count.sample_with(rng);
                        for _ in 0..count {
                            out.push(
                                self.draw_start(rng, chunk_x, chunk_z, &cave.y, min_y, height),
                            );
                        }
                    }
                }
                GatePlacement::PerStart => {
                    let count = cave.count.sample_with(rng);
                    for _ in 0..count {
                        if rng.next_float() < cave.probability {
                            out.push(
                                self.draw_start(rng, chunk_x, chunk_z, &cave.y, min_y, height),
                            );
                        }
                    }
                }
                GatePlacement::AfterCount => {
                    let count = cave.count.sample_with(rng);
                    if rng.next_float() < cave.probability {
                        for _ in 0..count {
                            out.push(
                                self.draw_start(rng, chunk_x, chunk_z, &cave.y, min_y, height),
                            );
                        }
                    }
                }
            },
            // Canyons have no `count` field: one probability gate, then at
            // most one start. GatePlacement therefore does not apply.
            ConfiguredCarver::Canyon(canyon) => {
                if rng.next_float() < canyon.probability {
                    out.push(self.draw_start(rng, chunk_x, chunk_z, &canyon.y, min_y, height));
                }
            }
        }
    }

    /// Draws one start position inside chunk `(chunk_x, chunk_z)`.
    fn draw_start<D: CarverDraws>(
        &self,
        rng: &mut D,
        chunk_x: i32,
        chunk_z: i32,
        y_provider: &HeightProvider,
        min_y: i32,
        height: i32,
    ) -> CarverStart {
        let local_x = rng.next_bounded(16) as i32;
        let (local_z, y) = match self.draw_order {
            StartDrawOrder::Xyz => {
                let y = y_provider.sample_with(rng, min_y, height);
                (rng.next_bounded(16) as i32, y)
            }
            StartDrawOrder::Xzy => {
                let z = rng.next_bounded(16) as i32;
                (z, y_provider.sample_with(rng, min_y, height))
            }
        };
        CarverStart {
            x: chunk_x * 16 + local_x,
            y,
            z: chunk_z * 16 + local_z,
        }
    }
}

/// Chunk coordinates of `index` inside a 4x4 seed region.
fn region_chunk(region_x: i32, region_z: i32, index: i32, columns_first: bool) -> (i32, i32) {
    let (dx, dz) = if columns_first {
        (index / SEED_REGION_CHUNKS, index % SEED_REGION_CHUNKS)
    } else {
        (index % SEED_REGION_CHUNKS, index / SEED_REGION_CHUNKS)
    };
    (
        region_x * SEED_REGION_CHUNKS + dx,
        region_z * SEED_REGION_CHUNKS + dz,
    )
}

/// Steps per statistical worm system.
///
/// NOTE: the original calibration (~159 step-centre voxels per system in a
/// radius-zeroed probe) was a misreading — re-examination of the surviving
/// probe dump shows 11 room ellipsoids (3,796 voxels), not 25 systems, and
/// zero-radius tunnels collapse entirely, so the true walk length is
/// unmeasured. 160 is retained only as the gated statistical placeholder.
pub const WORM_STEPS: u32 = 160;

/// Base tunnel radius before the configured multipliers.
///
/// Calibrated statistically (see [`statistical_worm_mask`]): the configured
/// horizontal multiplier for `minecraft:cave` is uniform `[0.7, 1.4)`, so a
/// base radius of 1.3 blocks gives cross-sections of ~1-2 blocks radius,
/// the volume scale of measured vanilla cave systems after the density
/// caves that already exist in the terrain are accounted for.
pub const WORM_BASE_RADIUS: f32 = 1.3;

/// Chunk radius of start positions whose worms may reach the target chunk.
///
/// A 160-step wandering walk typically travels a few chunks from its start,
/// and vanilla systems are continuous across borders: generating only the
/// target chunk's own starts would clip almost every worm at the border
/// (measured: ~15 of 160 steps stay in-chunk). Starts from the
/// `(2R+1) x (2R+1)` neighbourhood are therefore walked in world
/// coordinates and stamped into the target chunk.
pub const WORM_NEIGHBOR_RADIUS: i32 = 4;

/// Steps between cheese-room widenings inside one worm system.
///
/// Vanilla cave systems widen into "rooms" (cheese caverns) along the tunnel,
/// bounded here to `WORM_STEPS / ROOM_INTERVAL` rooms per system so the cost
/// stays inside the gated statistical budget.
pub const ROOM_INTERVAL: u32 = 32;

/// Deterministic work counters for one statistical carve (perf asserts use
/// these instead of elapsed time).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CarverWorkCounters {
    /// Ellipsoids stamped (tunnel steps + cheese rooms + canyon slices).
    pub ellipsoids: u64,
    /// Carving-mask cells set by those stamps.
    pub cells_set: u64,
}

/// Builds the carving mask of one chunk from a *statistical* worm model.
///
/// This is deliberately gated: the seed chain that decides vanilla start
/// positions is still unknown (0/168 traced fixtures match), so starts are
/// drawn with the correct distributions (per-chunk probability gate,
/// `very_biased_to_bottom` count, configured Y range, both from
/// [`CarverRng`]) but at wrong positions. The walk itself is a statistical
/// placeholder (~160 steps per system, uncalibrated — see [`WORM_STEPS`];
/// effective radius growing as `r0 * (1 + 0.30 t)`, and the `floor_level`
/// vertical cutoff (`y >= centre_y + floor_level * r_v`). Radius multipliers and
/// `floor_level` are sampled per system from the configured providers.
/// Room (cheese) widening and canyons are not modelled. Worm streams are
/// seeded by the *start* chunk, so a system crossing into this chunk stamps
/// the same cells as when the neighbouring chunk itself is generated.
#[must_use]
pub fn statistical_worm_mask(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    carvers: &[ConfiguredCarver],
) -> CarvingMask {
    statistical_worm_mask_with_steps(world_seed, chunk_x, chunk_z, carvers, WORM_STEPS)
}

/// Whether the statistical carver pass should run by default.
///
/// `false` (see the module docs): the pass is deterministic and
/// order-independent — starts are seeded per start-chunk and worms are
/// walked in world coordinates — but its cost (81 neighbour chunks x
/// [`WORM_STEPS`] stamps, plus the caller's full-mask scan) is not yet
/// proven inside the 2.5 ms/chunk `generate_chunk` budget. The generator
/// gate (`with_statistical_carvers` in `vanilla/mod.rs`) remains the
/// switch; this constant records the intended default for that wiring.
pub const STATISTICAL_CARVERS_ENABLED_BY_DEFAULT: bool = false;

/// Bounded-cost variant of [`statistical_worm_mask`]: `worm_steps` caps
/// each cave worm's walk (clamped to `1..=WORM_STEPS`); canyon walks use
/// the same budget scaled by [`CANYON_STEPS_PER_WORM_STEP`]. Deterministic
/// for a given `(world_seed, chunk, carvers, worm_steps)`.
#[must_use]
pub fn statistical_worm_mask_with_steps(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    carvers: &[ConfiguredCarver],
    worm_steps: u32,
) -> CarvingMask {
    statistical_worm_mask_counted(world_seed, chunk_x, chunk_z, carvers, worm_steps).0
}

/// [`statistical_worm_mask_with_steps`] plus deterministic work counters
/// (ellipsoids stamped, cells set) for cost asserts that never read a clock.
#[must_use]
pub fn statistical_worm_mask_counted(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    carvers: &[ConfiguredCarver],
    worm_steps: u32,
) -> (CarvingMask, CarverWorkCounters) {
    let worm_steps = worm_steps.clamp(1, WORM_STEPS);
    let mut mask = CarvingMask::new();
    let mut counters = CarverWorkCounters::default();
    let starts_model = CarverRng::new(world_seed);
    for (carver_index, carver) in carvers.iter().enumerate() {
        for dcx in -WORM_NEIGHBOR_RADIUS..=WORM_NEIGHBOR_RADIUS {
            for dcz in -WORM_NEIGHBOR_RADIUS..=WORM_NEIGHBOR_RADIUS {
                let (ncx, ncz) = (chunk_x + dcx, chunk_z + dcz);
                match carver {
                    ConfiguredCarver::Cave(cave) => {
                        let starts = starts_model.starts(ncx, ncz, carver, -64, 384);
                        for (system_index, start) in starts.iter().enumerate() {
                            let seed = worm_system_seed(
                                world_seed,
                                ncx,
                                ncz,
                                carver_index as i64,
                                system_index as i64,
                            );
                            let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
                            carve_worm_system(
                                &mut mask,
                                chunk_x,
                                chunk_z,
                                cave,
                                start,
                                &mut rng,
                                worm_steps,
                                &mut counters,
                            );
                        }
                    }
                    ConfiguredCarver::Canyon(canyon) => {
                        if let Some(start) =
                            canyon_start(world_seed, ncx, ncz, carver_index as i64, canyon)
                        {
                            let seed =
                                worm_system_seed(world_seed, ncx, ncz, carver_index as i64, 0);
                            let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
                            carve_canyon_system(
                                &mut mask,
                                chunk_x,
                                chunk_z,
                                canyon,
                                &start,
                                &mut rng,
                                worm_steps,
                                &mut counters,
                            );
                        }
                    }
                }
            }
        }
    }
    (mask, counters)
}

/// Whether the vanilla-style carver pass should run by default.
///
/// `false` for the same reason as [`STATISTICAL_CARVERS_ENABLED_BY_DEFAULT`]:
/// cost is bounded and counted ([`worst_case_ellipsoids`]) but not yet
/// bench-proven inside the 2.5 ms/chunk budget, and the start chain is a
/// candidate rather than confirmed. This records the intended successor
/// of the statistical pass; the coordinator flips the generator flag in
/// `vanilla/mod.rs` and points it at [`vanilla_carver_mask_with_budget`]
/// (ideally [`CarverBudget::BOUNDED`]) once a release bench passes.
pub const VANILLA_STYLE_CARVERS_ENABLED_BY_DEFAULT: bool = false;

/// Largest source-chunk radius (in chunks) a [`CarverBudget`] may request.
///
/// The full statistical neighbourhood ([`WORM_NEIGHBOR_RADIUS`], 9x9 = 81
/// source chunks) is the cap: larger radii would multiply the worst case
/// quadratically for worms that statistically almost never reach.
pub const MAX_VANILLA_SOURCE_RADIUS: i32 = WORM_NEIGHBOR_RADIUS;

/// Bounded work budget for [`vanilla_carver_mask_with_budget`].
///
/// `worm_steps` caps each cave worm's walk (clamped to `1..=WORM_STEPS`,
/// exactly like [`statistical_worm_mask_with_steps`]); canyon walks use
/// the same budget scaled by `CANYON_STEPS_PER_WORM_STEP` (2).
/// `source_radius_chunks` is the Chebyshev radius, in chunks, of source
/// chunks whose starts are propagated into the target (clamped to
/// `0..=MAX_VANILLA_SOURCE_RADIUS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CarverBudget {
    /// Cave walk length per system.
    pub worm_steps: u32,
    /// Source-chunk neighbourhood radius around the target chunk.
    pub source_radius_chunks: i32,
}

impl CarverBudget {
    /// Full-quality budget: identical parameters to [`statistical_worm_mask`]
    /// (160 steps, 9x9 source neighbourhood). For a lone cave carver the
    /// resulting mask is bit-identical to the statistical one.
    pub const FULL: Self = Self {
        worm_steps: WORM_STEPS,
        source_radius_chunks: WORM_NEIGHBOR_RADIUS,
    };

    /// Bounded budget proposed as the default-on candidate: 48 steps from
    /// a 5x5 source neighbourhood (25 sources). Worst-case ellipsoid
    /// stamps drop ~13x versus [`Self::FULL`] (see [`worst_case_ellipsoids`])
    /// at the cost of shorter, more localised systems.
    pub const BOUNDED: Self = Self {
        worm_steps: 48,
        source_radius_chunks: 2,
    };

    /// Clamps the budget into the supported ranges. Builders and the
    /// worst-case functions all sanitise first, so a bound computed for a
    /// budget always covers the mask built with that same budget.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            worm_steps: self.worm_steps.clamp(1, WORM_STEPS),
            source_radius_chunks: self
                .source_radius_chunks
                .clamp(0, MAX_VANILLA_SOURCE_RADIUS),
        }
    }
}

impl Default for CarverBudget {
    fn default() -> Self {
        Self::FULL
    }
}

/// One start together with the chunk that sourced it — the unit vanilla
/// propagates across chunk borders: a system is seeded by its *source*
/// chunk, so recomputing it while generating any chunk it reaches stamps
/// identical world cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourcedCarverStart {
    /// The start position (world coordinates).
    pub start: CarverStart,
    /// Chunk the start was drawn for.
    pub source_chunk_x: i32,
    /// Chunk the start was drawn for.
    pub source_chunk_z: i32,
    /// Index of the carver in the caller's carver list.
    pub carver_index: usize,
    /// Index of this start within its source chunk's starts for that carver.
    pub system_index: usize,
}

/// Source-chunk offsets `(dcx, dcz)` in deterministic order (`dcx` outer,
/// `dcz` inner, each `-radius..=radius`; negative radius means none).
///
/// # Reach note
///
/// A cave walk advances ~1 block/step with a wandering heading, so its
/// *typical* displacement after `s` steps is far below `s` blocks; the
/// radius is therefore a statistical reach, not a worst-case tangent
/// bound (worst case `worm_steps` blocks, `3 * worm_steps` for canyons at
/// the clamped distance factor). Systems starting beyond the radius that
/// wander into the target are missed — an accepted approximation of
/// vanilla's mask propagation, recorded here rather than hidden.
#[must_use]
pub fn source_chunk_offsets(radius: i32) -> Vec<(i32, i32)> {
    let mut offsets = Vec::new();
    for dcx in -radius..=radius {
        for dcz in -radius..=radius {
            offsets.push((dcx, dcz));
        }
    }
    offsets
}

/// All configuration-driven starts from the `(2*radius+1)²` source chunks
/// around `(target_x, target_z)`, with provenance, in
/// [`source_chunk_offsets`] order (then carver order, then system order).
/// Deterministic for a given model/carver list: generation order cannot
/// change the result.
#[must_use]
pub fn sourced_carver_starts(
    model: &CarverRng,
    target_x: i32,
    target_z: i32,
    radius: i32,
    carvers: &[ConfiguredCarver],
    min_y: i32,
    height: i32,
) -> Vec<SourcedCarverStart> {
    let mut sourced = Vec::new();
    for (dcx, dcz) in source_chunk_offsets(radius) {
        let (ncx, ncz) = (target_x + dcx, target_z + dcz);
        for (carver_index, carver) in carvers.iter().enumerate() {
            for (system_index, start) in model
                .starts(ncx, ncz, carver, min_y, height)
                .iter()
                .enumerate()
            {
                sourced.push(SourcedCarverStart {
                    start: *start,
                    source_chunk_x: ncx,
                    source_chunk_z: ncz,
                    carver_index,
                    system_index,
                });
            }
        }
    }
    sourced
}

/// Builds the carving mask of one chunk on the vanilla-style path with
/// [`CarverBudget::FULL`]. See [`vanilla_carver_mask_with_budget`].
#[must_use]
pub fn vanilla_carver_mask(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    carvers: &[ConfiguredCarver],
) -> CarvingMask {
    vanilla_carver_mask_with_budget(world_seed, chunk_x, chunk_z, carvers, CarverBudget::FULL)
}

/// [`vanilla_carver_mask`] plus deterministic work counters.
#[must_use]
pub fn vanilla_carver_mask_counted(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    carvers: &[ConfiguredCarver],
) -> (CarvingMask, CarverWorkCounters) {
    vanilla_carver_mask_counted_with_budget(
        world_seed,
        chunk_x,
        chunk_z,
        carvers,
        CarverBudget::FULL,
    )
}

/// Builds the carving mask of one chunk on the vanilla-style path under
/// `budget`: starts for every configured carver (cave and canyon alike)
/// are drawn by [`CarverRng::vanilla_candidate`] from each source chunk
/// in the budget's neighbourhood, then walked in world coordinates and
/// stamped into the target chunk. Cross-border systems therefore appear
/// consistently in every chunk they reach, from any generation order.
#[must_use]
pub fn vanilla_carver_mask_with_budget(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    carvers: &[ConfiguredCarver],
    budget: CarverBudget,
) -> CarvingMask {
    vanilla_carver_mask_counted_with_budget(world_seed, chunk_x, chunk_z, carvers, budget).0
}

/// [`vanilla_carver_mask_with_budget`] plus deterministic work counters
/// (ellipsoids stamped, cells set — see [`CarverWorkCounters`]).
#[must_use]
pub fn vanilla_carver_mask_counted_with_budget(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    carvers: &[ConfiguredCarver],
    budget: CarverBudget,
) -> (CarvingMask, CarverWorkCounters) {
    let (cave_mask, canyon_mask, counters) = vanilla_carver_masks_split_counted_with_budget(
        world_seed, chunk_x, chunk_z, carvers, budget,
    );
    let mut mask = cave_mask;
    mask.union_with(&canyon_mask);
    (mask, counters)
}

/// Split variant of [`vanilla_carver_mask_counted_with_budget`]: returns
/// the cave mask and the canyon mask separately (plus combined counters).
///
/// The split exists for mask filters with per-kind semantics in the
/// caller — chiefly top-material protection ([`protect_top_material`]),
/// which must seal cave systems below the surface layer but must not lid
/// a canyon trench. A caller that needs no such filter uses the combined
/// builders above.
#[must_use]
pub fn vanilla_carver_masks_split_counted_with_budget(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    carvers: &[ConfiguredCarver],
    budget: CarverBudget,
) -> (CarvingMask, CarvingMask, CarverWorkCounters) {
    let budget = budget.sanitized();
    let mut cave_mask = CarvingMask::new();
    let mut canyon_mask = CarvingMask::new();
    let mut counters = CarverWorkCounters::default();
    let model = CarverRng::vanilla_candidate(world_seed);
    for sourced in sourced_carver_starts(
        &model,
        chunk_x,
        chunk_z,
        budget.source_radius_chunks,
        carvers,
        -64,
        384,
    ) {
        let Some(carver) = carvers.get(sourced.carver_index) else {
            continue;
        };
        let seed = worm_system_seed(
            world_seed,
            sourced.source_chunk_x,
            sourced.source_chunk_z,
            sourced.carver_index as i64,
            sourced.system_index as i64,
        );
        let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
        match carver {
            ConfiguredCarver::Cave(cave) => carve_worm_system(
                &mut cave_mask,
                chunk_x,
                chunk_z,
                cave,
                &sourced.start,
                &mut rng,
                budget.worm_steps,
                &mut counters,
            ),
            ConfiguredCarver::Canyon(canyon) => carve_canyon_system(
                &mut canyon_mask,
                chunk_x,
                chunk_z,
                canyon,
                &sourced.start,
                &mut rng,
                budget.worm_steps,
                &mut counters,
            ),
        }
    }
    (cave_mask, canyon_mask, counters)
}

/// Upper bound on ellipsoid stamps for `budget` over `carvers`: every
/// source chunk contributes its provider-maximum system count (cave) or
/// one system (canyon, probability gate assumed passed), each cave system
/// stamps `steps + steps/ROOM_INTERVAL` ellipsoids (tunnel + rooms) and
/// each canyon `2 * steps`. Sanitises `budget` first, so the bound covers
/// exactly the budgeted builders.
#[must_use]
pub fn worst_case_ellipsoids(carvers: &[ConfiguredCarver], budget: CarverBudget) -> u64 {
    let budget = budget.sanitized();
    let sources = source_count(budget.source_radius_chunks);
    let steps = u64::from(budget.worm_steps);
    let rooms = steps / u64::from(ROOM_INTERVAL.max(1));
    let per_source = carvers.iter().fold(0u64, |sum, carver| {
        let systems = match carver {
            ConfiguredCarver::Cave(cave) => u64::try_from(cave.count.maximum().max(0)).unwrap_or(0),
            ConfiguredCarver::Canyon(_) => 1,
        };
        let per_system = match carver {
            ConfiguredCarver::Cave(_) => steps.saturating_add(rooms),
            ConfiguredCarver::Canyon(_) => {
                steps.saturating_mul(u64::from(CANYON_STEPS_PER_WORM_STEP))
            }
        };
        sum.saturating_add(systems.saturating_mul(per_system))
    });
    sources.saturating_mul(per_source)
}

/// Upper bound on mask cells set (the `cells_set` counter may count the
/// same cell from several stamps, so this bounds *sets*, not unique
/// cells) for `budget` over `carvers`, using provider-maximum radii
/// mirrored from the walk clamps in `carve_worm_system` /
/// `carve_canyon_system`. Sanitises `budget` first.
#[must_use]
pub fn worst_case_cells_set(carvers: &[ConfiguredCarver], budget: CarverBudget) -> u64 {
    let budget = budget.sanitized();
    let sources = source_count(budget.source_radius_chunks);
    let steps = u64::from(budget.worm_steps);
    let rooms = steps / u64::from(ROOM_INTERVAL.max(1));
    let per_source = carvers.iter().fold(0u64, |sum, carver| {
        let (systems, per_system_cells) = match carver {
            ConfiguredCarver::Cave(cave) => {
                let (tunnel, room) = cave_stamp_cell_bounds(cave);
                (
                    u64::try_from(cave.count.maximum().max(0)).unwrap_or(0),
                    steps
                        .saturating_mul(tunnel)
                        .saturating_add(rooms.saturating_mul(room)),
                )
            }
            ConfiguredCarver::Canyon(canyon) => (
                1,
                steps
                    .saturating_mul(u64::from(CANYON_STEPS_PER_WORM_STEP))
                    .saturating_mul(canyon_stamp_cell_bound(canyon)),
            ),
        };
        sum.saturating_add(systems.saturating_mul(per_system_cells))
    });
    sources.saturating_mul(per_source)
}

/// Number of source chunks in a sanitised radius-`r` neighbourhood.
fn source_count(radius: i32) -> u64 {
    let side = u64::try_from(2 * radius.max(0) + 1).unwrap_or(0);
    side.saturating_mul(side)
}

/// Cells in the axis-aligned bounding box of one ellipsoid stamp
/// (`(2*ceil(r_h)+1)^2 * (2*ceil(r_v)+1)`), an upper bound on cells one
/// stamp sets.
fn ellipsoid_bbox_cells(rh: f32, rv: f32) -> u64 {
    let rx = u64::try_from(rh.abs().ceil() as i64).unwrap_or(0);
    let ry = u64::try_from(rv.abs().ceil() as i64).unwrap_or(0);
    (2 * rx + 1)
        .saturating_mul(2 * rx + 1)
        .saturating_mul(2 * ry + 1)
}

/// (tunnel, room) bounding-box cell bounds for one cave system, mirroring
/// the radius computation and clamps of `carve_worm_system` at provider
/// maxima (including the `1 + 0.30` growth factor and room widening).
fn cave_stamp_cell_bounds(cave: &CaveCarverConfig) -> (u64, u64) {
    let thickness_scale = (0.6 + 0.2 * cave.thickness.maximum()).clamp(0.5, 1.8);
    let grow = 1.3;
    let rh =
        cave.horizontal_radius_multiplier.maximum() * WORM_BASE_RADIUS * thickness_scale * grow;
    let start_multiplier = cave
        .start_vertical_radius_multiplier
        .map_or(1.0, |provider| provider.maximum().clamp(0.5, 8.0));
    let rv = cave.vertical_radius_multiplier.maximum()
        * WORM_BASE_RADIUS
        * thickness_scale
        * grow
        * start_multiplier;
    let room_h = (rh * 2.4).max(2.0);
    let room_v = (rv * cave.room_vertical_radius_multiplier.maximum().max(0.1) * 2.4).max(1.2);
    (
        ellipsoid_bbox_cells(rh, rv),
        ellipsoid_bbox_cells(room_h, room_v),
    )
}

/// Bounding-box cell bound for one canyon slice, mirroring the clamps of
/// `carve_canyon_system` at provider maxima.
fn canyon_stamp_cell_bound(canyon: &CanyonCarverConfig) -> u64 {
    let horizontal = (1.2 * canyon.shape.horizontal_radius_factor.maximum()).clamp(0.6, 4.0)
        * (0.7 + 0.15 * canyon.shape.thickness.maximum()).clamp(0.5, 1.6);
    let vertical =
        (canyon.shape.y_scale * canyon.shape.vertical_radius_default_factor).clamp(2.0, 10.0);
    ellipsoid_bbox_cells(horizontal, vertical)
}

/// How many blocks below (and including) a column's surface block are
/// protected from carving: the top-material layer.
pub const TOP_PROTECTION_BLOCKS: i32 = 7;

/// What applying a carver mask should do to one carved cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarveCellAction {
    /// Replace the cell with air.
    Carve,
    /// Leave the cell's current block untouched (bedrock/fluid, aquifer
    /// barrier stone, or restored top material).
    Preserve,
    /// Fill the cell with lava (aquifer lava, or above the carver's
    /// resolved `lava_level`).
    FillLava,
}

/// Resolves one mask cell against everything the caller knows that the
/// mask cannot: the current block (`protected_material` — bedrock and
/// fluids, which vanilla carvers never replace), the column's surface Y
/// (top-material protection, [`TOP_PROTECTION_BLOCKS`]), the aquifer
/// decision at the cell ([`super::aquifer::AquiferFluid`]) and the
/// carver's resolved `lava_level`.
///
/// Precedence: preserve (protected material, aquifer `Solid` barrier, or
/// inside the top layer) > aquifer lava / above-lava-level fill > carve.
/// An aquifer `Water` cell is carved (an air pocket inside the flooded
/// cell, matching carvers running after aquifers); `Air`/`None` carve
/// subject to the lava fill. The caller in `vanilla/mod.rs` supplies
/// `protected_material` from its palette and, for the aquifer, a
/// `substance()` decision — see the module docs for the wiring point.
#[must_use]
pub fn resolve_carved_cell(
    world_y: i32,
    surface_y: Option<i32>,
    aquifer: Option<super::aquifer::AquiferFluid>,
    lava_level: Option<i32>,
    protected_material: bool,
) -> CarveCellAction {
    use super::aquifer::AquiferFluid;
    let in_top_layer = surface_y
        .is_some_and(|surface| world_y <= surface && world_y > surface - TOP_PROTECTION_BLOCKS);
    if protected_material || aquifer == Some(AquiferFluid::Solid) || in_top_layer {
        return CarveCellAction::Preserve;
    }
    if aquifer == Some(AquiferFluid::Lava) {
        return CarveCellAction::FillLava;
    }
    if aquifer == Some(AquiferFluid::Water) {
        return CarveCellAction::Carve;
    }
    if lava_level.is_some_and(|level| world_y > level) {
        return CarveCellAction::FillLava;
    }
    CarveCellAction::Carve
}

/// Clears every mask bit inside the top-material layer of its column:
/// for each local column, the [`TOP_PROTECTION_BLOCKS`] blocks ending at
/// `surface_ys[lx * 16 + lz]` (the same layout `vanilla/mod.rs` builds)
/// are un-carved, so applying the mask afterwards restores/keeps the
/// original surface blocks. Apply this to a *cave* mask (see
/// [`vanilla_carver_masks_split_counted_with_budget`]); canyon cells
/// above the surface layer are unaffected because only the top layer of
/// each column is cleared, and a canyon caller that wants the trench
/// open to the sky simply does not call this on the canyon mask.
pub fn protect_top_material(mask: &mut CarvingMask, min_y: i32, surface_ys: &[i32]) {
    for lx in 0..CARVING_MASK_WIDTH {
        for lz in 0..CARVING_MASK_WIDTH {
            let Some(&surface_y) = surface_ys.get(lx * CARVING_MASK_WIDTH + lz) else {
                continue;
            };
            for world_y in (surface_y + 1 - TOP_PROTECTION_BLOCKS)..=surface_y {
                let mask_y = world_y - min_y;
                if (0..CARVING_MASK_HEIGHT as i32).contains(&mask_y) {
                    mask.clear(lx, mask_y as usize, lz);
                }
            }
        }
    }
}

/// Clears every mask bit where `query` decides the aquifer barrier is
/// stone ([`super::aquifer::AquiferFluid::Solid`]), keeping the barrier
/// wall between two fluid bodies intact under the carve. `query` is
/// called in deterministic `(lx, lz, my)` order with world coordinates;
/// the caller supplies the density `Aquifer::substance` needs (the
/// aquifer API itself takes `(x, y, z, density)` — at mask-apply time in
/// `vanilla/mod.rs` that density must be re-sampled or captured during
/// terrain fill; see the module docs).
pub fn protect_aquifer_barrier<F>(
    mask: &mut CarvingMask,
    chunk_x: i32,
    chunk_z: i32,
    min_y: i32,
    mut query: F,
) where
    F: FnMut(i32, i32, i32) -> super::aquifer::AquiferFluid,
{
    for lx in 0..CARVING_MASK_WIDTH {
        for lz in 0..CARVING_MASK_WIDTH {
            for mask_y in 0..CARVING_MASK_HEIGHT {
                if !mask.get(lx, mask_y, lz) {
                    continue;
                }
                let world_y = min_y + mask_y as i32;
                let fluid = query(
                    chunk_x * CARVING_MASK_WIDTH as i32 + lx as i32,
                    world_y,
                    chunk_z * CARVING_MASK_WIDTH as i32 + lz as i32,
                );
                if fluid == super::aquifer::AquiferFluid::Solid {
                    mask.clear(lx, mask_y, lz);
                }
            }
        }
    }
}

/// Walk-length ratio between canyon and cave worms at the same budget.
const CANYON_STEPS_PER_WORM_STEP: u32 = 2;

/// Statistical canyon start for one chunk: the `probability` gate, then
/// one start (canyons have no `count`). Drawn from the same per-start-chunk
/// stream family as cave worms, so it is deterministic and reproducible
/// from any generation order.
fn canyon_start(
    world_seed: i64,
    chunk_x: i32,
    chunk_z: i32,
    carver_index: i64,
    canyon: &CanyonCarverConfig,
) -> Option<CarverStart> {
    let seed = worm_system_seed(world_seed, chunk_x, chunk_z, carver_index, 0);
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
    if rng.next_float() >= canyon.probability {
        return None;
    }
    let x = chunk_x * 16 + rng.next_int_bounded_java31(16) as i32;
    let z = chunk_z * 16 + rng.next_int_bounded_java31(16) as i32;
    let y = canyon.y.sample_with(&mut rng, -64, 384);
    Some(CarverStart { x, y, z })
}

/// Walks one canyon: a long, near-straight ravine stamped with tall,
/// narrow ellipsoids. `vertical_rotation` drifts the pitch; the trench
/// is carved through its full vertical radius (floor cutoff at -1).
#[allow(clippy::too_many_arguments)]
fn carve_canyon_system(
    mask: &mut CarvingMask,
    chunk_x: i32,
    chunk_z: i32,
    canyon: &CanyonCarverConfig,
    start: &CarverStart,
    rng: &mut Xoroshiro128PlusPlus,
    worm_steps: u32,
    counters: &mut CarverWorkCounters,
) {
    let steps = worm_steps.saturating_mul(CANYON_STEPS_PER_WORM_STEP).max(1);
    let distance = canyon
        .shape
        .distance_factor
        .sample_with(rng)
        .clamp(0.5, 1.5);
    let thickness = canyon.shape.thickness.sample_with(rng);
    let horizontal = (1.2 * canyon.shape.horizontal_radius_factor.sample_with(rng)).clamp(0.6, 4.0)
        * (0.7 + 0.15 * thickness).clamp(0.5, 1.6);
    let vertical =
        (canyon.shape.y_scale * canyon.shape.vertical_radius_default_factor).clamp(2.0, 10.0);
    let rotation = canyon
        .vertical_rotation
        .map_or(0.0, |provider| provider.sample_with(rng))
        .clamp(-0.25, 0.25);
    let mut yaw = rng.next_float() * std::f32::consts::TAU;
    let mut pitch = rotation;
    let (mut px, mut py, mut pz) = (start.x as f32, start.y as f32, start.z as f32);
    for _ in 0..steps {
        counters.ellipsoids += 1;
        counters.cells_set += stamp_ellipsoid(
            mask, chunk_x, chunk_z, px, py, pz, horizontal, vertical, -1.0,
        );
        pitch = (pitch + rotation * 0.02).clamp(-0.45, 0.45);
        yaw += (rng.next_float() - 0.5) * 0.08;
        let (sy, cy) = pitch.sin_cos();
        px += yaw.cos() * cy * distance;
        py = (py + sy * distance).clamp(-58.0, 240.0);
        pz += yaw.sin() * cy * distance;
    }
}

/// Deterministic worm stream seed for one system starting in `(ncx, ncz)`.
fn worm_system_seed(
    world_seed: i64,
    ncx: i32,
    ncz: i32,
    carver_index: i64,
    system_index: i64,
) -> i64 {
    world_seed
        .wrapping_add(i64::from(ncx).wrapping_mul(LEGACY_CHUNK_SEED_X))
        .wrapping_add(i64::from(ncz).wrapping_mul(LEGACY_CHUNK_SEED_Z))
        .wrapping_add(carver_index.wrapping_mul(0x9E37_79B9_u64 as i64))
        .wrapping_add(system_index.wrapping_mul(0x85EB_CA6B_u64 as i64))
}

/// Walks one worm system from `start`, stamping ellipsoids into `mask`.
///
/// Shape fidelity within the gated statistical model: the configured
/// `thickness` scales the tunnel radius (thin "spaghetti" vs wide "noodle"),
/// `vertical_radius_multiplier`/`horizontal_radius_multiplier` set the
/// cross-section, `start_vertical_radius_multiplier` widens the first few
/// steps, and a cheese room widened by
/// `room_vertical_radius_multiplier` is stamped every [`ROOM_INTERVAL`]
/// steps. Every stamp is counted in `counters`; the walk length is fixed by
/// `worm_steps`, so cost stays bounded and deterministic.
#[allow(clippy::too_many_arguments)]
fn carve_worm_system(
    mask: &mut CarvingMask,
    chunk_x: i32,
    chunk_z: i32,
    cave: &CaveCarverConfig,
    start: &CarverStart,
    rng: &mut Xoroshiro128PlusPlus,
    worm_steps: u32,
    counters: &mut CarverWorkCounters,
) {
    let thickness = cave.thickness.sample_with(rng);
    // Thin tunnels ("spaghetti") vs fat ones ("noodle"): a bounded
    // thickness response around the calibrated base radius.
    let thickness_scale = (0.6 + 0.2 * thickness).clamp(0.5, 1.8);
    let horizontal =
        cave.horizontal_radius_multiplier.sample_with(rng) * WORM_BASE_RADIUS * thickness_scale;
    let vertical =
        cave.vertical_radius_multiplier.sample_with(rng) * WORM_BASE_RADIUS * thickness_scale;
    let start_vertical_multiplier = cave
        .start_vertical_radius_multiplier
        .map_or(1.0, |provider| provider.sample_with(rng).clamp(0.5, 8.0));
    let room_multiplier = cave.room_vertical_radius_multiplier.sample_with(rng);
    let floor = cave.floor_level.sample_with(rng);
    let mut yaw = rng.next_float() * std::f32::consts::TAU;
    let mut pitch = (rng.next_float() - 0.5) * 0.2;
    let (mut px, mut py, mut pz) = (start.x as f32, start.y as f32, start.z as f32);
    for step in 0..worm_steps {
        let t = step as f32 / worm_steps.max(1) as f32;
        // Effective radius grows along the walk: r_eff(t) ~ r0 (1 + 0.30 t).
        let grow = 1.0 + 0.30 * t;
        let start_boost = if step < 4 {
            start_vertical_multiplier
        } else {
            1.0
        };
        let (rh, rv) = (horizontal * grow, vertical * grow * start_boost);
        counters.ellipsoids += 1;
        counters.cells_set += stamp_ellipsoid(mask, chunk_x, chunk_z, px, py, pz, rh, rv, floor);
        // Cheese room at every room interval: a wider, mostly horizontal
        // cavern centred on the tunnel, with the vertical radius driven by
        // the configured room multiplier (never carving below the floor).
        if step > 0 && step % ROOM_INTERVAL == 0 {
            let room_h = (rh * 2.4).max(2.0);
            let room_v = (rv * room_multiplier.max(0.1) * 2.4).max(1.2);
            counters.ellipsoids += 1;
            counters.cells_set += stamp_ellipsoid(
                mask,
                chunk_x,
                chunk_z,
                px,
                py,
                pz,
                room_h,
                room_v,
                floor.min(-0.25),
            );
        }
        // Advance one block along the heading, then jitter the heading:
        // yaw wanders freely, pitch stays shallow and mean-reverts.
        pitch = (pitch + (rng.next_float() - 0.5) * 0.25).clamp(-0.45, 0.45);
        pitch *= 0.98;
        yaw += (rng.next_float() - 0.5) * 0.7;
        let (sy, cy) = pitch.sin_cos();
        px += yaw.cos() * cy;
        py += sy;
        pz += yaw.sin() * cy;
        py = py.clamp(-58.0, 240.0);
    }
}

/// Stamps one ellipsoid step into the mask, honouring the floor cutoff.
/// Returns the number of mask cells newly set (already-set cells are not
/// double counted, so counters remain deterministic and additive).
#[allow(clippy::too_many_arguments)]
fn stamp_ellipsoid(
    mask: &mut CarvingMask,
    chunk_x: i32,
    chunk_z: i32,
    cx: f32,
    cy: f32,
    cz: f32,
    rh: f32,
    rv: f32,
    floor_level: f32,
) -> u64 {
    let (rx, ry, rz) = (rh.ceil() as i32, rv.ceil() as i32, rh.ceil() as i32);
    let (icx, icy, icz) = (cx.round() as i32, cy.round() as i32, cz.round() as i32);
    // Cheap reject: an ellipsoid whose bounding box is disjoint from the
    // target chunk sets nothing there (neighbouring worms spend most steps
    // outside any one chunk). Mask- and counter-identical to the full scan.
    let (min_wx, min_wz) = (chunk_x * 16, chunk_z * 16);
    let min_wy = crate::world_core::anvil::MIN_WORLD_Y;
    if icx + rx < min_wx
        || icx - rx > min_wx + CARVING_MASK_WIDTH as i32 - 1
        || icz + rz < min_wz
        || icz - rz > min_wz + CARVING_MASK_WIDTH as i32 - 1
        || icy + ry < min_wy
        || icy - ry > min_wy + CARVING_MASK_HEIGHT as i32 - 1
    {
        return 0;
    }
    // Vertical cutoff: only cells at or above centre + floor * r_v are carved.
    let cutoff_y = cy + floor_level * rv;
    let mut set = 0u64;
    for dx in -rx..=rx {
        for dz in -rz..=rz {
            for dy in -ry..=ry {
                let ex = dx as f32 / rh.max(0.05);
                let ey = dy as f32 / rv.max(0.05);
                let ez = dz as f32 / rh.max(0.05);
                if ex * ex + ey * ey + ez * ez > 1.0 {
                    continue;
                }
                let (wx, wy, wz) = (icx + dx, icy + dy, icz + dz);
                if (wy as f32) < cutoff_y {
                    continue;
                }
                let (lx, lz) = (wx - chunk_x * 16, wz - chunk_z * 16);
                if !(0..16).contains(&lx) || !(0..16).contains(&lz) {
                    continue;
                }
                let my = wy - crate::world_core::anvil::MIN_WORLD_Y;
                if (0..384).contains(&my) {
                    mask.set(lx as usize, my as usize, lz as usize);
                    set += 1;
                }
            }
        }
    }
    set
}

/// `java.util.Random.nextLong()` composed from the available 32-bit draws.
fn next_legacy_long(rng: &mut LegacyRandom) -> i64 {
    let high = i64::from(rng.next_int());
    let low = i64::from(rng.next_int() as u32);
    (high << 32) | low
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Pinned self-golden: cave mask hash at seed 5, chunk (1, 1), full walk.
    const CAVE_MASK_FIXTURE_HASH: u64 = 17325336207932965118;
    /// Pinned self-golden: canyon mask hash at seed 5, chunk (1, 1), full walk.
    const CANYON_MASK_FIXTURE_HASH: u64 = 15935940263558035369;

    /// Locates the extracted vanilla datapack used by the integration tests.
    ///
    /// Follows the repository convention of `RADBYTE_VANILLA_DATAPACK_DIR` and
    /// additionally probes the development baseline checkout under the
    /// platform temporary directory, so the test runs in this workspace.
    fn vanilla_carver_dir() -> Option<std::path::PathBuf> {
        if let Ok(dir) = std::env::var("RADBYTE_VANILLA_DATAPACK_DIR") {
            let path = std::path::Path::new(&dir).join("data/minecraft/worldgen/carver");
            if path.is_dir() {
                return Some(path);
            }
        }
        let path = std::env::temp_dir()
            .join("opencode/radbyte_vanilla_baseline/datapack/data/minecraft/worldgen/carver");
        path.is_dir().then_some(path)
    }

    #[test]
    fn vanilla_carver_jsons_all_parse() {
        let Some(dir) = vanilla_carver_dir() else {
            return;
        };
        let mut parsed = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("carver dir") {
            let path = entry.expect("carver entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("carver json");
            let value: Value = serde_json::from_str(&text).expect("valid carver json");
            let carver = parse_configured_carver(&value)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("");
            match (name, &carver) {
                ("canyon", ConfiguredCarver::Canyon(_)) => {}
                ("canyon", _) => panic!("{name}.json did not parse as a canyon"),
                (_, ConfiguredCarver::Canyon(_)) if name != "canyon" => {
                    panic!("{name}.json parsed as a canyon")
                }
                _ => {}
            }
            parsed.push((name.to_owned(), carver));
        }
        parsed.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            parsed
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            vec!["canyon", "cave", "cave_extra_underground", "nether_cave"],
            "expected the four vanilla configured carvers"
        );
        let cave = parsed
            .iter()
            .find(|(name, _)| name == "cave")
            .map(|(_, carver)| carver)
            .expect("cave carver");
        let ConfiguredCarver::Cave(cave) = cave else {
            panic!("cave.json must be a cave carver");
        };
        assert!(cave.weird_thickness_bias);
        assert_eq!(
            cave.count,
            IntProvider::VeryBiasedToBottom {
                min_inclusive: 0,
                max_inclusive: 14,
            }
        );
        let nether = parsed
            .iter()
            .find(|(name, _)| name == "nether_cave")
            .map(|(_, carver)| carver)
            .expect("nether_cave carver");
        let ConfiguredCarver::Cave(nether) = nether else {
            panic!("nether_cave.json must be a cave carver");
        };
        assert!(
            !nether.weird_thickness_bias,
            "absent flag defaults to false"
        );
        assert_eq!(
            nether.start_vertical_radius_multiplier,
            Some(FloatProvider::Constant(5.0))
        );
    }

    #[test]
    fn parses_cave_and_canyon_with_constant_shorthands() {
        let cave = json!({
            "type": "minecraft:cave",
            "probability": 0.15,
            "y": {"type": "minecraft:uniform",
                  "min_inclusive": {"above_bottom": 8},
                  "max_inclusive": {"absolute": 180}},
            "lava_level": {"type": "minecraft:constant", "value": {"absolute": -54}},
            "count": 3,
            "floor_level": -0.7,
            "horizontal_radius_multiplier": 1.0,
            "vertical_radius_multiplier": 1.0,
            "room_vertical_radius_multiplier": 0.5,
            "thickness": {"type": "minecraft:trapezoid", "min": 0.0, "max": 6.0, "plateau": 2.0},
            "weird_thickness_bias": false
        });
        let carver = parse_configured_carver(&cave).expect("cave parses");
        let ConfiguredCarver::Cave(cave) = carver else {
            panic!("expected a cave carver");
        };
        assert_eq!(cave.count, IntProvider::Constant(3));
        assert_eq!(cave.floor_level, FloatProvider::Constant(-0.7));
        assert_eq!(
            cave.lava_level,
            Some(HeightProvider::Constant(VerticalAnchor::Absolute(-54)))
        );
        assert_eq!(
            cave.thickness,
            FloatProvider::Trapezoid {
                min: 0.0,
                max: 6.0,
                plateau: 2.0,
            }
        );

        let canyon = json!({
            "type": "minecraft:canyon",
            "probability": 0.01,
            "y": {"type": "minecraft:uniform",
                  "min_inclusive": {"absolute": 10},
                  "max_inclusive": {"absolute": 67}},
            "shape": {
                "distance_factor": {"type": "minecraft:uniform", "min_inclusive": 0.75, "max_exclusive": 1.0},
                "horizontal_radius_factor": {"type": "minecraft:uniform", "min_inclusive": 0.75, "max_exclusive": 1.0},
                "thickness": {"type": "minecraft:trapezoid", "min": 0.0, "max": 6.0, "plateau": 2.0},
                "vertical_radius_center_factor": 0.0,
                "vertical_radius_default_factor": 1.0,
                "width_smoothness": 3,
                "y_scale": 3.0
            },
            "vertical_rotation": {"type": "minecraft:uniform", "min_inclusive": -0.125, "max_exclusive": 0.125}
        });
        let carver = parse_configured_carver(&canyon).expect("canyon parses");
        let ConfiguredCarver::Canyon(canyon) = carver else {
            panic!("expected a canyon carver");
        };
        assert_eq!(canyon.shape.width_smoothness, 3);
        assert_eq!(canyon.shape.y_scale, 3.0);
        assert!(canyon.vertical_rotation.is_some());
    }

    #[test]
    fn worm_mask_is_deterministic_and_crosses_chunk_borders() {
        let cave_json = json!({
            "type": "minecraft:cave",
            "probability": 0.15,
            "y": {"type": "minecraft:uniform",
                  "min_inclusive": {"above_bottom": 8},
                  "max_inclusive": {"absolute": 180}},
            "count": {"type": "minecraft:very_biased_to_bottom", "min_inclusive": 0, "max_inclusive": 14},
            "floor_level": {"type": "minecraft:uniform", "min_inclusive": -1.0, "max_exclusive": -0.4},
            "horizontal_radius_multiplier": {"type": "minecraft:uniform", "min_inclusive": 0.7, "max_exclusive": 1.4},
            "vertical_radius_multiplier": {"type": "minecraft:uniform", "min_inclusive": 0.8, "max_exclusive": 1.3},
            "room_vertical_radius_multiplier": {"type": "minecraft:uniform", "min_inclusive": 0.1, "max_exclusive": 0.9},
            "thickness": {"type": "minecraft:trapezoid", "min": 0.0, "max": 3.0, "plateau": 1.0},
            "weird_thickness_bias": true
        });
        let carver = parse_configured_carver(&cave_json).expect("cave");
        // Chunk (1, 1) has no starts of its own under the model seed chain,
        // but worms starting in neighbouring chunks cross into it: the mask
        // must be non-empty there (border continuity), and reproducible.
        let first = statistical_worm_mask(5, 1, 1, std::slice::from_ref(&carver));
        let second = statistical_worm_mask(5, 1, 1, std::slice::from_ref(&carver));
        assert_eq!(first, second, "worm mask must be deterministic");
        assert!(
            first.count() > 100,
            "expected neighbour worms to stamp chunk (1,1), got {} cells",
            first.count()
        );
    }

    #[test]
    fn canyon_mask_is_deterministic_and_carves_somewhere() {
        let canyon_json = json!({
            "type": "minecraft:canyon",
            "probability": 0.5,
            "y": {"type": "minecraft:uniform",
                  "min_inclusive": {"absolute": 10},
                  "max_inclusive": {"absolute": 67}},
            "shape": {
                "distance_factor": {"type": "minecraft:uniform", "min_inclusive": 0.75, "max_exclusive": 1.0},
                "horizontal_radius_factor": {"type": "minecraft:uniform", "min_inclusive": 0.75, "max_exclusive": 1.0},
                "thickness": {"type": "minecraft:trapezoid", "min": 0.0, "max": 6.0, "plateau": 2.0},
                "vertical_radius_center_factor": 0.0,
                "vertical_radius_default_factor": 1.0,
                "width_smoothness": 3,
                "y_scale": 3.0
            },
            "vertical_rotation": {"type": "minecraft:uniform", "min_inclusive": -0.125, "max_exclusive": 0.125}
        });
        let carver = parse_configured_carver(&canyon_json).expect("canyon");
        let mut found = None;
        'outer: for seed in 0..16_i64 {
            for (cx, cz) in [(0, 0), (1, 1), (-3, 2)] {
                let mask = statistical_worm_mask(seed, cx, cz, std::slice::from_ref(&carver));
                if mask.count() > 0 {
                    found = Some((seed, cx, cz, mask));
                    break 'outer;
                }
            }
        }
        let (seed, cx, cz, mask) = found.expect("canyon carves in some probed chunk");
        let again = statistical_worm_mask(seed, cx, cz, std::slice::from_ref(&carver));
        assert_eq!(mask, again, "canyon mask must be deterministic");
        let bounded =
            statistical_worm_mask_with_steps(seed, cx, cz, std::slice::from_ref(&carver), 1);
        assert!(
            bounded.count() <= mask.count(),
            "1-step canyon ({}) must not exceed full walk ({})",
            bounded.count(),
            mask.count()
        );
    }

    #[test]
    fn bounded_worm_steps_are_monotonic_and_clamped() {
        let cave_json = json!({
            "type": "minecraft:cave",
            "probability": 0.15,
            "y": {"type": "minecraft:uniform",
                  "min_inclusive": {"above_bottom": 8},
                  "max_inclusive": {"absolute": 180}},
            "count": {"type": "minecraft:very_biased_to_bottom", "min_inclusive": 0, "max_inclusive": 14},
            "floor_level": {"type": "minecraft:uniform", "min_inclusive": -1.0, "max_exclusive": -0.4},
            "horizontal_radius_multiplier": {"type": "minecraft:uniform", "min_inclusive": 0.7, "max_exclusive": 1.4},
            "vertical_radius_multiplier": {"type": "minecraft:uniform", "min_inclusive": 0.8, "max_exclusive": 1.3},
            "room_vertical_radius_multiplier": {"type": "minecraft:uniform", "min_inclusive": 0.1, "max_exclusive": 0.9},
            "thickness": {"type": "minecraft:trapezoid", "min": 0.0, "max": 3.0, "plateau": 1.0},
            "weird_thickness_bias": true
        });
        let carver = parse_configured_carver(&cave_json).expect("cave");
        let one = statistical_worm_mask_with_steps(5, 1, 1, std::slice::from_ref(&carver), 1);
        let zero = statistical_worm_mask_with_steps(5, 1, 1, std::slice::from_ref(&carver), 0);
        let full =
            statistical_worm_mask_with_steps(5, 1, 1, std::slice::from_ref(&carver), WORM_STEPS);
        assert_eq!(one, zero, "step budget clamps to at least 1");
        assert!(
            one.count() <= full.count(),
            "bounded walk ({}) must not exceed full walk ({})",
            one.count(),
            full.count()
        );
        assert_eq!(
            full,
            statistical_worm_mask(5, 1, 1, std::slice::from_ref(&carver)),
            "full budget must reproduce the default mask"
        );
    }

    #[test]
    fn unknown_carver_type_is_rejected_with_context() {
        let error = parse_configured_carver(&json!({
            "type": "minecraft:worm",
            "probability": 0.1
        }))
        .expect_err("unknown carver type must fail");
        assert!(error.contains("minecraft:worm"), "{error}");
        assert!(error.contains("minecraft:cave"), "{error}");
    }

    #[test]
    fn carving_mask_set_get_and_count_round_trip() {
        let mut mask = CarvingMask::new();
        assert_eq!(mask.count(), 0);
        assert!(!mask.get(0, 0, 0));
        mask.set(0, 0, 0);
        mask.set(15, 383, 15);
        mask.set(7, 192, 9);
        mask.set(7, 192, 9);
        assert_eq!(mask.count(), 3);
        assert!(mask.get(0, 0, 0));
        assert!(mask.get(15, 383, 15));
        assert!(mask.get(7, 192, 9));
        assert!(!mask.get(1, 0, 0));
        assert!(!mask.get(7, 192, 8));
        assert_eq!(CarvingMask::default(), CarvingMask::new());
    }

    #[test]
    fn carving_mask_indexes_every_position_exactly_once() {
        let mut mask = CarvingMask::new();
        for y in 0..CARVING_MASK_HEIGHT {
            for z in 0..CARVING_MASK_WIDTH {
                for x in 0..CARVING_MASK_WIDTH {
                    mask.set(x, y, z);
                }
            }
        }
        assert_eq!(
            mask.count(),
            CARVING_MASK_WIDTH * CARVING_MASK_HEIGHT * CARVING_MASK_WIDTH
        );
        assert!(mask.get(0, 0, 0));
        assert!(mask.get(15, 383, 15));
    }

    #[test]
    fn provider_sampling_stays_within_bounds_and_is_deterministic() {
        let float = FloatProvider::parse(&json!({
            "type": "minecraft:trapezoid", "min": 0.0, "max": 3.0, "plateau": 1.0
        }))
        .expect("float provider");
        let int = IntProvider::parse(&json!({
            "type": "minecraft:very_biased_to_bottom", "min_inclusive": 0, "max_inclusive": 14
        }))
        .expect("int provider");
        let height = HeightProvider::parse(&json!({
            "type": "minecraft:uniform",
            "min_inclusive": {"above_bottom": 8},
            "max_inclusive": {"absolute": 180}
        }))
        .expect("height provider");

        let mut rng = Xoroshiro128PlusPlus::from_seed(1234);
        let mut ints = Vec::new();
        for _ in 0..10_000 {
            let value = float.sample(&mut rng);
            assert!((0.0..=3.0).contains(&value), "float out of bounds: {value}");
            let value = int.sample(&mut rng);
            assert!((0..=14).contains(&value), "int out of bounds: {value}");
            ints.push(value);
            let value = height.sample(&mut rng, -64, 384);
            assert!(
                (-56..=180).contains(&value),
                "height out of bounds: {value}"
            );
        }
        assert!(
            ints.contains(&0),
            "very_biased_to_bottom should reach the minimum"
        );
        assert!(
            ints.contains(&14),
            "very_biased_to_bottom should reach the maximum"
        );

        let mut a = Xoroshiro128PlusPlus::from_seed(99);
        let mut b = Xoroshiro128PlusPlus::from_seed(99);
        for _ in 0..16 {
            assert_eq!(float.sample(&mut a), float.sample(&mut b));
            assert_eq!(int.sample(&mut a), int.sample(&mut b));
            assert_eq!(
                height.sample(&mut a, -64, 384),
                height.sample(&mut b, -64, 384)
            );
        }
    }

    #[test]
    fn constant_and_uniform_providers_use_their_bounds() {
        let constant = FloatProvider::parse(&json!(-0.7)).expect("bare number");
        assert_eq!(constant, FloatProvider::Constant(-0.7));
        let uniform = FloatProvider::parse(&json!({
            "type": "minecraft:uniform", "min_inclusive": 0.8, "max_exclusive": 1.3
        }))
        .expect("uniform float");
        let mut rng = Xoroshiro128PlusPlus::from_seed(7);
        for _ in 0..1_000 {
            let value = uniform.sample(&mut rng);
            assert!(
                (0.8..1.3).contains(&value),
                "uniform float out of bounds: {value}"
            );
        }
        let int_uniform = IntProvider::parse(&json!({
            "type": "minecraft:uniform", "min_inclusive": 5, "max_inclusive": 9
        }))
        .expect("uniform int");
        for _ in 0..1_000 {
            let value = int_uniform.sample(&mut rng);
            assert!(
                (5..=9).contains(&value),
                "uniform int out of bounds: {value}"
            );
        }
    }

    #[test]
    fn vertical_anchors_resolve_against_the_column() {
        assert_eq!(VerticalAnchor::Absolute(10).resolve(-64, 384), 10);
        assert_eq!(VerticalAnchor::AboveBottom(8).resolve(-64, 384), -56);
        assert_eq!(VerticalAnchor::BelowTop(1).resolve(-64, 384), 318);
        assert_eq!(
            parse_vertical_anchor(&json!({"below_top": 1})).expect("anchor"),
            VerticalAnchor::BelowTop(1)
        );
        assert_eq!(
            parse_vertical_anchor(&json!(42)).expect("bare anchor"),
            VerticalAnchor::Absolute(42)
        );
        assert!(parse_vertical_anchor(&json!({"nope": 1})).is_err());
    }

    /// Cave config with the given providers and every other field pinned.
    fn test_cave(probability: f32, count: IntProvider, y: HeightProvider) -> CaveCarverConfig {
        CaveCarverConfig {
            probability,
            y,
            lava_level: None,
            count,
            floor_level: FloatProvider::Constant(0.0),
            horizontal_radius_multiplier: FloatProvider::Constant(1.0),
            vertical_radius_multiplier: FloatProvider::Constant(1.0),
            room_vertical_radius_multiplier: FloatProvider::Constant(1.0),
            thickness: FloatProvider::Constant(1.0),
            weird_thickness_bias: false,
            start_vertical_radius_multiplier: None,
        }
    }

    #[test]
    fn legacy_draws_follow_java_random_contract() {
        // Two identically seeded streams stay in lockstep.
        let mut a = LegacyRandom::from_seed(1234);
        let mut b = LegacyRandom::from_seed(1234);
        for _ in 0..256 {
            assert_eq!(a.next_bounded(16), b.next_bounded(16));
            assert_eq!(a.next_bounded(1), b.next_bounded(1));
            assert_eq!(a.next_bounded(237), b.next_bounded(237));
            assert_eq!(a.next_float().to_bits(), b.next_float().to_bits());
        }
        // Draws respect their bounds.
        let mut rng = LegacyRandom::from_seed(-9);
        for _ in 0..1_000 {
            let float = rng.next_float();
            assert!((0.0..1.0).contains(&float), "next_float: {float}");
            assert!(rng.next_bounded(16) < 16);
            assert!(rng.next_bounded(237) < 237);
            assert_eq!(rng.next_bounded(1), 0);
        }
    }

    #[test]
    fn carver_rng_is_deterministic_and_chain_dependent() {
        let carver = ConfiguredCarver::Cave(test_cave(
            1.0,
            IntProvider::Constant(1),
            HeightProvider::Constant(VerticalAnchor::Absolute(100)),
        ));
        let rng = CarverRng::new(5);
        let first = rng.starts(2, 1, &carver, -64, 384);
        assert_eq!(first, rng.starts(2, 1, &carver, -64, 384));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].y, 100);

        let other = rng
            .with_chain(CarverSeedChain::PerChunkLargeFeature)
            .starts(2, 1, &carver, -64, 384);
        assert_eq!(other.len(), 1);
        assert_ne!(first, other, "different chains must derive different seeds");
    }

    #[test]
    fn carver_starts_stay_inside_chunk_and_height_range() {
        let carver = ConfiguredCarver::Cave(test_cave(
            1.0,
            IntProvider::Constant(4),
            HeightProvider::Uniform {
                min_inclusive: VerticalAnchor::Absolute(-56),
                max_inclusive: VerticalAnchor::Absolute(180),
            },
        ));
        for chain in [
            CarverSeedChain::SeedChunkStride4Rows,
            CarverSeedChain::SeedChunkStride4Columns,
            CarverSeedChain::PerChunkLargeFeature,
            CarverSeedChain::PerChunkXorPosition,
            CarverSeedChain::XoroshiroPositional,
            CarverSeedChain::SeedChunkXoroshiro,
            CarverSeedChain::SeedChunkFork,
        ] {
            let rng = CarverRng::new(99).with_chain(chain);
            for chunk_x in -3..=3 {
                for chunk_z in -3..=3 {
                    let starts = rng.starts(chunk_x, chunk_z, &carver, -64, 384);
                    assert_eq!(starts.len(), 4, "{chain:?} at ({chunk_x}, {chunk_z})");
                    for start in starts {
                        assert!(
                            (chunk_x * 16..chunk_x * 16 + 16).contains(&start.x),
                            "{chain:?} x {} outside chunk {chunk_x}",
                            start.x
                        );
                        assert!(
                            (chunk_z * 16..chunk_z * 16 + 16).contains(&start.z),
                            "{chain:?} z {} outside chunk {chunk_z}",
                            start.z
                        );
                        assert!(
                            (-56..=180).contains(&start.y),
                            "{chain:?} y {} outside the height provider range",
                            start.y
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn gate_placement_controls_the_number_of_starts() {
        let y = HeightProvider::Constant(VerticalAnchor::Absolute(64));
        let never = ConfiguredCarver::Cave(test_cave(0.0, IntProvider::Constant(3), y));
        let always = ConfiguredCarver::Cave(test_cave(1.0, IntProvider::Constant(3), y));
        for gate in [
            GatePlacement::BeforeCount,
            GatePlacement::PerStart,
            GatePlacement::AfterCount,
        ] {
            let rng = CarverRng::new(7).with_gate(gate);
            assert!(rng.starts(0, 0, &never, -64, 384).is_empty());
            assert_eq!(rng.starts(0, 0, &always, -64, 384).len(), 3);
        }
        // Canyons: one probability gate, at most one start, no count draw.
        let canyon = |probability: f32| {
            ConfiguredCarver::Canyon(CanyonCarverConfig {
                probability,
                y,
                lava_level: None,
                shape: CanyonShapeConfig {
                    distance_factor: FloatProvider::Constant(1.0),
                    horizontal_radius_factor: FloatProvider::Constant(1.0),
                    thickness: FloatProvider::Constant(1.0),
                    vertical_radius_center_factor: 0.0,
                    vertical_radius_default_factor: 1.0,
                    width_smoothness: 3,
                    y_scale: 3.0,
                },
                vertical_rotation: None,
            })
        };
        for gate in [
            GatePlacement::BeforeCount,
            GatePlacement::PerStart,
            GatePlacement::AfterCount,
        ] {
            let rng = CarverRng::new(7).with_gate(gate);
            assert!(rng.starts(0, 0, &canyon(0.0), -64, 384).is_empty());
            let starts = rng.starts(0, 0, &canyon(1.0), -64, 384);
            assert_eq!(starts.len(), 1, "{gate:?}");
            assert_eq!(starts[0].y, 64);
            assert_eq!(starts, rng.starts(0, 0, &canyon(1.0), -64, 384));
        }
    }

    /// FNV-1a over the mask words plus the popcount: a stable fixture hash
    /// that changes when any carved cell moves.
    fn mask_hash(mask: &CarvingMask) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for word in mask.words.iter() {
            hash ^= *word;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= mask.count() as u64;
        hash.wrapping_mul(0x0000_0100_0000_01b3)
    }

    /// Cave config exercised by the pinned mask fixtures.
    fn fixture_cave() -> ConfiguredCarver {
        ConfiguredCarver::Cave(test_cave(
            0.15,
            IntProvider::VeryBiasedToBottom {
                min_inclusive: 0,
                max_inclusive: 14,
            },
            HeightProvider::Uniform {
                min_inclusive: VerticalAnchor::AboveBottom(8),
                max_inclusive: VerticalAnchor::Absolute(180),
            },
        ))
    }

    /// Canyon config exercised by the pinned mask fixtures.
    fn fixture_canyon() -> ConfiguredCarver {
        ConfiguredCarver::Canyon(CanyonCarverConfig {
            probability: 0.5,
            y: HeightProvider::Uniform {
                min_inclusive: VerticalAnchor::Absolute(10),
                max_inclusive: VerticalAnchor::Absolute(67),
            },
            lava_level: None,
            shape: CanyonShapeConfig {
                distance_factor: FloatProvider::Constant(0.85),
                horizontal_radius_factor: FloatProvider::Constant(0.9),
                thickness: FloatProvider::Constant(2.0),
                vertical_radius_center_factor: 0.0,
                vertical_radius_default_factor: 1.0,
                width_smoothness: 3,
                y_scale: 3.0,
            },
            vertical_rotation: Some(FloatProvider::Constant(0.05)),
        })
    }

    #[test]
    fn carver_masks_match_pinned_fixture_hashes() {
        // Self-goldens: pinned from this implementation at the Wave 22
        // fixture seed so any mask change is a loud diff. Update together
        // with an intended shape change, never silently.
        let (cave_mask, _) = statistical_worm_mask_counted(
            5,
            1,
            1,
            std::slice::from_ref(&fixture_cave()),
            WORM_STEPS,
        );
        assert_eq!(mask_hash(&cave_mask), CAVE_MASK_FIXTURE_HASH);
        let (canyon_mask, _) = statistical_worm_mask_counted(
            5,
            1,
            1,
            std::slice::from_ref(&fixture_canyon()),
            WORM_STEPS,
        );
        assert_eq!(mask_hash(&canyon_mask), CANYON_MASK_FIXTURE_HASH);
        // Bounded step budget hashes are distinct from the full walk.
        let (short_mask, _) =
            statistical_worm_mask_counted(5, 1, 1, std::slice::from_ref(&fixture_cave()), 8);
        assert_ne!(mask_hash(&short_mask), CAVE_MASK_FIXTURE_HASH);
    }

    #[test]
    fn carver_work_counters_are_deterministic_and_bounded() {
        let carver = fixture_cave();
        let (first, counters) =
            statistical_worm_mask_counted(5, 1, 1, std::slice::from_ref(&carver), WORM_STEPS);
        let (second, again) =
            statistical_worm_mask_counted(5, 1, 1, std::slice::from_ref(&carver), WORM_STEPS);
        assert_eq!(first, second);
        assert_eq!(counters, again, "counters must be deterministic");
        assert!(counters.ellipsoids > 0);
        assert!(
            counters.cells_set >= first.count() as u64,
            "stamp count includes overlaps, so it is at least the unique mask size"
        );
        // 81 start chunks x at most 14 starts x (steps + rooms).
        let per_system = u64::from(WORM_STEPS + WORM_STEPS / ROOM_INTERVAL);
        assert!(counters.ellipsoids <= 81 * 14 * per_system);
        // Generation order cannot change the mask or the counters.
        let _ = statistical_worm_mask(5, -3, 7, std::slice::from_ref(&carver));
        let (third, third_counters) =
            statistical_worm_mask_counted(5, 1, 1, std::slice::from_ref(&carver), WORM_STEPS);
        assert_eq!(first, third);
        assert_eq!(counters, third_counters);
    }

    #[test]
    fn thickness_and_room_multipliers_widen_the_carved_volume() {
        let base = test_cave(
            0.15,
            IntProvider::Constant(4),
            HeightProvider::Constant(VerticalAnchor::Absolute(80)),
        );
        let carve = |cave: &CaveCarverConfig| {
            statistical_worm_mask_counted(
                11,
                0,
                0,
                std::slice::from_ref(&ConfiguredCarver::Cave(cave.clone())),
                WORM_STEPS,
            )
            .1
            .cells_set
        };
        let mut thin = base.clone();
        thin.thickness = FloatProvider::Constant(0.0);
        let mut thick = base.clone();
        thick.thickness = FloatProvider::Constant(6.0);
        assert!(
            carve(&thick) > carve(&thin),
            "thicker tunnels must set more cells"
        );

        let mut small_rooms = base.clone();
        small_rooms.room_vertical_radius_multiplier = FloatProvider::Constant(0.1);
        let mut large_rooms = base;
        large_rooms.room_vertical_radius_multiplier = FloatProvider::Constant(1.0);
        assert!(
            carve(&large_rooms) > carve(&small_rooms),
            "room multiplier must widen cheese rooms"
        );
    }

    #[test]
    fn vanilla_candidate_starts_are_deterministic_with_provenance() {
        let cave = fixture_cave();
        let canyon = fixture_canyon();
        let carvers = [cave.clone(), canyon.clone()];
        let model = CarverRng::vanilla_candidate(5);
        // Radius 0 reproduces the plain per-chunk starts for both types.
        let own = sourced_carver_starts(&model, 1, 1, 0, &carvers[1..], -64, 384);
        assert_eq!(
            own.iter().map(|s| s.start).collect::<Vec<_>>(),
            model.starts(1, 1, &carvers[1], -64, 384)
        );
        // Full neighbourhood: deterministic, provenance matches the chunk
        // each start was drawn inside, and every source chunk contributes.
        let first = sourced_carver_starts(&model, 1, 1, 2, &carvers, -64, 384);
        let second = sourced_carver_starts(&model, 1, 1, 2, &carvers, -64, 384);
        assert_eq!(first, second, "sourced starts must be deterministic");
        assert!(!first.is_empty());
        for sourced in &first {
            assert!(
                (sourced.source_chunk_x * 16..sourced.source_chunk_x * 16 + 16)
                    .contains(&sourced.start.x),
                "start x {} outside its source chunk {}",
                sourced.start.x,
                sourced.source_chunk_x
            );
            assert!(
                (sourced.source_chunk_z * 16..sourced.source_chunk_z * 16 + 16)
                    .contains(&sourced.start.z),
                "start z {} outside its source chunk {}",
                sourced.start.z,
                sourced.source_chunk_z
            );
            assert!(
                (sourced.source_chunk_x - 1).abs() <= 2 && (sourced.source_chunk_z - 1).abs() <= 2,
                "source ({}, {}) outside radius 2 of (1, 1)",
                sourced.source_chunk_x,
                sourced.source_chunk_z
            );
        }
        assert_eq!(source_chunk_offsets(2).len(), 25);
        assert!(source_chunk_offsets(-1).is_empty());
    }

    #[test]
    fn vanilla_mask_matches_statistical_for_lone_cave_and_hashes_deterministically() {
        let cave = fixture_cave();
        let vanilla = vanilla_carver_mask_counted(5, 1, 1, std::slice::from_ref(&cave));
        let vanilla_again = vanilla_carver_mask_counted(5, 1, 1, std::slice::from_ref(&cave));
        assert_eq!(
            vanilla, vanilla_again,
            "same-seed vanilla mask hash equality"
        );
        assert_eq!(
            mask_hash(&vanilla.0),
            CAVE_MASK_FIXTURE_HASH,
            "lone-cave vanilla mask must equal the pinned statistical mask"
        );
        assert_eq!(
            vanilla.0,
            statistical_worm_mask(5, 1, 1, std::slice::from_ref(&cave))
        );
        // Canyon starts now come from CarverRng, so the vanilla canyon mask
        // is deterministic but need not equal the statistical pinned hash.
        let canyon = fixture_canyon();
        let first = vanilla_carver_mask(5, 1, 1, std::slice::from_ref(&canyon));
        let second = vanilla_carver_mask(5, 1, 1, std::slice::from_ref(&canyon));
        assert_eq!(first, second, "vanilla canyon mask must be deterministic");
    }

    #[test]
    fn vanilla_split_masks_separate_cave_and_canyon_systems() {
        let (cave_mask, canyon_mask, _) = vanilla_carver_masks_split_counted_with_budget(
            5,
            1,
            1,
            std::slice::from_ref(&fixture_cave()),
            CarverBudget::FULL,
        );
        assert!(cave_mask.count() > 0);
        assert_eq!(canyon_mask.count(), 0, "no canyon carver configured");
        let (cave_mask, canyon_mask, _) = vanilla_carver_masks_split_counted_with_budget(
            5,
            1,
            1,
            std::slice::from_ref(&fixture_canyon()),
            CarverBudget::FULL,
        );
        assert_eq!(cave_mask.count(), 0, "no cave carver configured");
        let _ = canyon_mask;
        // Combined builder is exactly the union of the split masks.
        let carvers = [fixture_cave(), fixture_canyon()];
        let (cave_mask, canyon_mask, _) = vanilla_carver_masks_split_counted_with_budget(
            5,
            1,
            1,
            &carvers,
            CarverBudget::BOUNDED,
        );
        let mut union = cave_mask;
        union.union_with(&canyon_mask);
        assert_eq!(
            union,
            vanilla_carver_mask_with_budget(5, 1, 1, &carvers, CarverBudget::BOUNDED)
        );
    }

    #[test]
    fn cross_border_worm_stamps_identical_border_row_in_both_chunks() {
        // Dense cave carver (gate always passes, 4 systems per source
        // chunk) so border crossings are plentiful at a fixed seed.
        let carver = ConfiguredCarver::Cave(test_cave(
            1.0,
            IntProvider::Constant(4),
            HeightProvider::Constant(VerticalAnchor::Absolute(80)),
        ));
        let carvers = std::slice::from_ref(&carver);
        // Search a small deterministic seed/pair space for an east-west or
        // north-south border row carved on BOTH sides of the same world
        // border at the same (y, lateral) line — a worm stamped in world
        // coordinates, not clipped per chunk.
        let mut found = false;
        'outer: for seed in 0..8_i64 {
            let budget = CarverBudget::FULL;
            let west = vanilla_carver_mask_with_budget(seed, 0, 0, carvers, budget);
            let east = vanilla_carver_mask_with_budget(seed, 1, 0, carvers, budget);
            for my in 0..CARVING_MASK_HEIGHT {
                for lz in 0..CARVING_MASK_WIDTH {
                    if west.get(15, my, lz) && east.get(0, my, lz) {
                        found = true;
                        break 'outer;
                    }
                }
            }
            let north = vanilla_carver_mask_with_budget(seed, 0, 0, carvers, budget);
            let south = vanilla_carver_mask_with_budget(seed, 0, 1, carvers, budget);
            for my in 0..CARVING_MASK_HEIGHT {
                for lx in 0..CARVING_MASK_WIDTH {
                    if north.get(lx, my, 15) && south.get(lx, my, 0) {
                        found = true;
                        break 'outer;
                    }
                }
            }
        }
        assert!(found, "no cross-border worm row found in the probed space");
        // The same pair of chunk masks is reproduced exactly on rebuild
        // (generation-order independence for the shared world cells).
        let first = vanilla_carver_mask(3, 0, 0, carvers);
        let second = vanilla_carver_mask(3, 0, 0, carvers);
        assert_eq!(first, second);
    }

    #[test]
    fn vanilla_budget_counters_stay_within_worst_case_bounds() {
        let carvers = [fixture_cave(), fixture_canyon()];
        for budget in [CarverBudget::FULL, CarverBudget::BOUNDED] {
            let (mask, counters) =
                vanilla_carver_mask_counted_with_budget(5, 1, 1, &carvers, budget);
            assert!(
                counters.ellipsoids <= worst_case_ellipsoids(&carvers, budget),
                "{budget:?}: ellipsoids {} exceeds worst case {}",
                counters.ellipsoids,
                worst_case_ellipsoids(&carvers, budget)
            );
            assert!(
                counters.cells_set <= worst_case_cells_set(&carvers, budget),
                "{budget:?}: cells_set {} exceeds worst case {}",
                counters.cells_set,
                worst_case_cells_set(&carvers, budget)
            );
            assert!(counters.cells_set >= mask.count() as u64);
        }
        // Bounded budget does strictly less work than the full budget and
        // sanitising an out-of-range budget clamps it to the full bounds.
        let (_, bounded) =
            vanilla_carver_mask_counted_with_budget(5, 1, 1, &carvers, CarverBudget::BOUNDED);
        let (_, full) =
            vanilla_carver_mask_counted_with_budget(5, 1, 1, &carvers, CarverBudget::FULL);
        assert!(
            bounded.ellipsoids < full.ellipsoids,
            "bounded {} must stamp fewer ellipsoids than full {}",
            bounded.ellipsoids,
            full.ellipsoids
        );
        let absurd = CarverBudget {
            worm_steps: u32::MAX,
            source_radius_chunks: 99,
        };
        assert_eq!(absurd.sanitized(), CarverBudget::FULL);
        assert_eq!(
            worst_case_ellipsoids(&carvers, absurd),
            worst_case_ellipsoids(&carvers, CarverBudget::FULL)
        );
        assert_eq!(
            worst_case_cells_set(&carvers, absurd),
            worst_case_cells_set(&carvers, CarverBudget::FULL)
        );
    }

    #[test]
    fn top_material_protection_clears_only_the_top_layer() {
        let mut mask = CarvingMask::new();
        // Surface at world y=100 in every column; carve y=93..=105.
        for world_y in 93..=105_i32 {
            mask.set(3, (world_y + 64) as usize, 4);
            mask.set(3, (world_y + 64) as usize, 5);
        }
        let mut surface_ys = [100_i32; 256];
        surface_ys[3 * 16 + 5] = 90;
        protect_top_material(&mut mask, -64, &surface_ys);
        // Column z=4 (surface 100): top 7 = y 94..=100 cleared, y=93 and
        // everything above the surface untouched.
        for world_y in 94..=100_i32 {
            assert!(
                !mask.get(3, (world_y + 64) as usize, 4),
                "top-layer y={world_y} must be protected"
            );
        }
        assert!(mask.get(3, (93 + 64) as usize, 4), "below the layer carves");
        assert!(
            mask.get(3, (101 + 64) as usize, 4),
            "above surface unaffected"
        );
        // Column z=5 (surface 90): its top layer is y 84..=90, so a carved
        // y=90 cell clears while the carved 93..=105 cells stay.
        mask.set(3, (90 + 64) as usize, 5);
        protect_top_material(&mut mask, -64, &surface_ys);
        assert!(mask.get(3, (100 + 64) as usize, 5));
        assert!(
            !mask.get(3, (90 + 64) as usize, 5),
            "y=90 is the surface block of column z=5 and must be protected"
        );
    }

    #[test]
    fn aquifer_barrier_protection_clears_only_solid_cells() {
        use super::super::aquifer::AquiferFluid;
        let mut mask = CarvingMask::new();
        mask.set(1, 128, 2);
        mask.set(2, 128, 2);
        mask.set(3, 128, 2);
        protect_aquifer_barrier(&mut mask, 0, 0, -64, |x, y, z| {
            assert_eq!((y, z), (64, 2));
            if x == 2 {
                AquiferFluid::Solid
            } else if x == 3 {
                AquiferFluid::Water
            } else {
                AquiferFluid::Air
            }
        });
        assert!(mask.get(1, 128, 2), "dry cell still carved");
        assert!(!mask.get(2, 128, 2), "barrier solid cell preserved");
        assert!(mask.get(3, 128, 2), "water cell still carved");
    }

    #[test]
    fn resolve_carved_cell_precedence_is_preserve_then_lava_then_carve() {
        use super::super::aquifer::AquiferFluid;
        // Protected material and aquifer barrier always preserve.
        assert_eq!(
            resolve_carved_cell(0, None, None, None, true),
            CarveCellAction::Preserve
        );
        assert_eq!(
            resolve_carved_cell(0, None, Some(AquiferFluid::Solid), Some(-54), false),
            CarveCellAction::Preserve
        );
        // Top layer preserves surface material (y in surface-6..=surface).
        assert_eq!(
            resolve_carved_cell(100, Some(100), None, None, false),
            CarveCellAction::Preserve
        );
        assert_eq!(
            resolve_carved_cell(94, Some(100), None, None, false),
            CarveCellAction::Preserve
        );
        assert_eq!(
            resolve_carved_cell(93, Some(100), None, None, false),
            CarveCellAction::Carve
        );
        assert_eq!(
            resolve_carved_cell(101, Some(100), None, None, false),
            CarveCellAction::Carve
        );
        // Aquifer lava fills; aquifer water carves; above the resolved
        // lava level fills with lava, at/below it carves.
        assert_eq!(
            resolve_carved_cell(0, None, Some(AquiferFluid::Lava), None, false),
            CarveCellAction::FillLava
        );
        assert_eq!(
            resolve_carved_cell(0, None, Some(AquiferFluid::Water), Some(-54), false),
            CarveCellAction::Carve
        );
        assert_eq!(
            resolve_carved_cell(-53, None, None, Some(-54), false),
            CarveCellAction::FillLava
        );
        assert_eq!(
            resolve_carved_cell(-54, None, None, Some(-54), false),
            CarveCellAction::Carve
        );
        assert_eq!(
            resolve_carved_cell(0, None, Some(AquiferFluid::Air), None, false),
            CarveCellAction::Carve
        );
    }
}
