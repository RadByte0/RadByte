//! Data model for vanilla configured carvers (`worldgen/carver/*.json`).
//!
//! This is stage 0 of carver support: it only parses and models the datapack
//! JSON (carver configuration, value providers and the carving mask). No
//! carving is performed here, so world generation output is unchanged.
//!
//! The JSON shapes mirror the 26.3 vanilla datapack under
//! `data/minecraft/worldgen/carver/` and the public Minecraft Wiki
//! "Configured carver" / "Custom world generation" documentation. Unknown
//! fields are ignored, exactly like the vanilla codecs do for extra data.

use serde_json::Value;

use super::random::Xoroshiro128PlusPlus;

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

    /// Samples a value from `rng`, always inside the provider's bounds.
    pub fn sample(&self, rng: &mut Xoroshiro128PlusPlus) -> f32 {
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

    /// Samples a value from `rng`, always inside the provider's bounds.
    pub fn sample(&self, rng: &mut Xoroshiro128PlusPlus) -> i32 {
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
                    min_inclusive + rng.next_int_bounded(span.saturating_add(1)) as i32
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
                    let bias = rng.next_int_bounded(span.saturating_add(1));
                    min_inclusive + rng.next_int_bounded(bias.saturating_add(1)) as i32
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
                    min + rng.next_int_bounded(span.saturating_add(1)) as i32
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
                min + rng.next_int_bounded(a as u32 + 1) as i32
                    + rng.next_int_bounded(b as u32 + 1) as i32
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
}
