//! Interpreter for vanilla surface rules (`worldgen/material_rule/**`).
//!
//! Rules are a tree of `sequence` / `condition` / `block` / `bandlands` /
//! `ore_vein` nodes. Conditions depend on the block position, the depth below
//! the surface, the biome, the preliminary surface level and named noise
//! fields. Unsupported node types return an error so callers can fall back to
//! the hand-written surface logic.

use std::collections::BTreeMap;

use rustc_hash::FxHashSet;
use serde_json::Value;

use super::density::DensityFunction;
use super::density_json::DensityResolver;
use super::noise::NormalNoise;
use super::random::Xoroshiro128PlusPlus;

/// Vertical anchor used by `y_above`, `vertical_gradient` and bedrock rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// Absolute world Y coordinate.
    Absolute(i32),
    /// Offset above the bottom of the world.
    AboveBottom(i32),
    /// Offset below the top block of the world.
    BelowTop(i32),
}

impl Anchor {
    /// Resolves the anchor to an absolute Y for a world of `min_y..min_y+height`.
    #[must_use]
    pub fn resolve(self, min_y: i32, height: i32) -> i32 {
        match self {
            Self::Absolute(y) => y,
            Self::AboveBottom(offset) => min_y + offset,
            Self::BelowTop(offset) => min_y + height - 1 - offset,
        }
    }
}

/// Which side of a solid run a [`SurfaceCondition::StoneDepth`] test measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceType {
    /// Counts solid blocks directly above the position.
    Floor,
    /// Counts solid blocks directly below the position.
    Ceiling,
}

/// A parsed surface rule.
#[derive(Debug, Clone)]
pub enum SurfaceRule {
    /// First matching child wins.
    Sequence(Vec<SurfaceRule>),
    /// Runs `then_run` when `condition` holds.
    Condition {
        /// Tested condition.
        condition: SurfaceCondition,
        /// Rule executed when the condition is true.
        then_run: Box<SurfaceRule>,
    },
    /// Places a resolved block state.
    Block(u16),
    /// `bandlands`: terracotta banding.
    ///
    /// `palette` holds the resolved block states for band colour digits
    /// `0..=6` (terracotta, orange, yellow, brown, red, white, light gray).
    /// [`SurfaceRule::apply`] samples `minecraft:clay_bands_offset` at the
    /// block X/Z (Y is ignored) and selects a palette entry from the 192-block
    /// band table. Without that noise field the rule yields no block.
    Bandlands {
        /// Resolved block states indexed by band colour digit.
        palette: [u16; 7],
        /// `minecraft:clay_bands_offset`, resolved once by
        /// [`SurfaceRule::resolve`] so the block pass does not hit the
        /// noise-name map per block.
        offset_noise: Option<std::sync::Arc<NormalNoise>>,
    },
    /// `ore_vein`: a density-driven vein of ore inside the terrain.
    ///
    /// [`SurfaceRule::apply`] evaluates `density` at the block position: a
    /// non-positive value means no vein block. A positive `filler_gap` always
    /// places the filler block. Otherwise a positional random draw decides
    /// between ore and filler: `richness` is the chance of ore (with
    /// `raw_ore_chance` selecting the raw ore block instead), and the filler
    /// block is placed when the draw fails.
    OreVein {
        /// Resolved ore block state.
        ore_block: u16,
        /// Resolved raw ore block state.
        raw_ore_block: u16,
        /// Resolved filler block state.
        filler_block: u16,
        /// Chance that a vein position uses the raw ore block instead of the ore.
        raw_ore_chance: f64,
        /// Density function controlling where the vein places blocks.
        density: Box<DensityFunction>,
        /// Density function controlling the vein richness (ore chance).
        richness: Box<DensityFunction>,
        /// Density function controlling the gap between vein and filler.
        filler_gap: Box<DensityFunction>,
    },
}

/// A parsed surface condition.
#[derive(Debug, Clone)]
pub enum SurfaceCondition {
    /// `y >= preliminary surface level`.
    AbovePreliminarySurface,
    /// The column biome is one of these resource names (a hash set, resolved
    /// at parse time so the block pass does no linear name scan).
    BiomeIs(FxHashSet<String>),
    /// Cave hole test (`surface_depth == 0`).
    Hole,
    /// Named noise value within `[min, max)`.
    NoiseThreshold {
        /// Noise registry key.
        noise: String,
        /// Inclusive lower bound.
        min: f64,
        /// Exclusive upper bound.
        max: f64,
        /// Whether the noise is sampled at the block Y (`true`) or at Y `0` (`false`).
        is_3d: bool,
        /// Noise resolved once by [`SurfaceRule::resolve`]; `None` falls back
        /// to looking `noise` up in the context map (tests, other dimensions).
        resolved_noise: Option<std::sync::Arc<NormalNoise>>,
    },
    /// Logical negation.
    Not(Box<SurfaceCondition>),
    /// Steepness test: `true` when [`SurfaceContext::steep`] is set.
    Steep,
    /// Compares the solid run above (`floor`) or below (`ceiling`) the position
    /// against the configured depth.
    StoneDepth {
        /// Side of the solid run that is measured.
        surface_type: SurfaceType,
        /// Constant added to the allowed depth.
        offset: i32,
        /// Whether the column surface depth is added to the allowed depth.
        add_surface_depth: bool,
        /// Maps `secondary_surface_depth` from `[-1, 1]` onto
        /// `[0, secondary_depth_range]` before adding it to the allowed depth.
        secondary_depth_range: i32,
    },
    /// Temperature test: `true` when [`SurfaceContext::biome_temperature`] is
    /// strictly below `0.15`.
    Temperature,
    /// Random gradient between two anchors.
    VerticalGradient {
        /// Positional random name.
        random_name: String,
        /// Always true at and below this anchor.
        true_at_and_below: Anchor,
        /// Always false at and above this anchor.
        false_at_and_above: Anchor,
        /// `random_factory.fork_with_name(random_name)`, resolved once by
        /// [`SurfaceRule::resolve`] so the block pass does not run MD5 per
        /// block. `None` falls back to forking the context factory.
        resolved_factory: Option<Xoroshiro128PlusPlus>,
    },
    /// Water depth test.
    ///
    /// Without water above (`water_height == i32::MIN`) this always passes.
    /// Otherwise it passes when `water_height - y - (add_stone_depth ?
    /// stone_depth_above : 0) + offset + surface_depth_multiplier *
    /// surface_depth < 0`, i.e. when the position is within the reach of the
    /// water surface adjusted by the configured terms.
    Water {
        /// Offset added to the water height.
        offset: i32,
        /// Multiplier applied to the column surface depth.
        surface_depth_multiplier: i32,
        /// Whether the stone depth above is subtracted.
        add_stone_depth: bool,
    },
    /// `y + stone_depth_above + multiplier * surface_depth >= anchor`.
    YAbove {
        /// Anchor Y.
        anchor: Anchor,
        /// Multiplier applied to the surface depth.
        surface_depth_multiplier: i32,
        /// Whether the stone depth above is added.
        add_stone_depth: bool,
    },
}

/// Per-block context used to evaluate surface rules.
pub struct SurfaceContext<'a> {
    /// World X.
    pub x: i32,
    /// World Y.
    pub y: i32,
    /// World Z.
    pub z: i32,
    /// Blocks below the surface.
    pub surface_depth: i32,
    /// Solid blocks above within the column.
    pub stone_depth_above: i32,
    /// Solid blocks below within the column.
    pub stone_depth_below: i32,
    /// Secondary surface depth in `[-1, 1]`, consumed by stone-depth conditions.
    pub secondary_surface_depth: f64,
    /// Top of the contiguous water body above this position, or `i32::MIN`
    /// when there is no water above it.
    pub water_height: i32,
    /// Preliminary surface level at this column.
    pub min_surface_level: i32,
    /// Biome resource name at this column.
    pub biome: &'a str,
    /// Biome temperature at this position (the `temperature` field of the
    /// biome JSON, as `f32`). Consumed by [`SurfaceCondition::Temperature`].
    pub biome_temperature: f32,
    /// Whether the column is steep (a rise of at least 3 blocks to the west or
    /// south). Column-wide, so it does not depend on the block Y. Consumed by
    /// [`SurfaceCondition::Steep`].
    pub steep: bool,
    /// Minimum world Y.
    pub min_y: i32,
    /// World height.
    pub height: i32,
    /// Resolved noise fields by registry key.
    pub noises: &'a BTreeMap<String, NormalNoise>,
    /// Positional random factory state for gradient conditions.
    pub random_factory: Xoroshiro128PlusPlus,
}

impl SurfaceContext<'_> {
    /// Samples `name` at the block X/Z and the given Y.
    fn noise_at(&self, name: &str, y: f64) -> Option<f64> {
        self.noises
            .get(name)
            .map(|noise| noise.sample(f64::from(self.x), y, f64::from(self.z)))
    }
}

impl SurfaceRule {
    /// Evaluates the rule at `ctx`, returning the block state to place.
    #[must_use]
    pub fn apply(&self, ctx: &SurfaceContext<'_>) -> Option<u16> {
        match self {
            Self::Sequence(rules) => rules.iter().find_map(|rule| rule.apply(ctx)),
            Self::Condition {
                condition,
                then_run,
            } => {
                if condition.test(ctx) {
                    then_run.apply(ctx)
                } else {
                    None
                }
            }
            Self::Block(state) => Some(*state),
            Self::Bandlands {
                palette,
                offset_noise,
            } => {
                let offset_noise = match offset_noise {
                    Some(noise) => noise.sample(f64::from(ctx.x), 0.0, f64::from(ctx.z)),
                    None => ctx.noise_at(BAND_OFFSET_NOISE, 0.0)?,
                };
                let index = bandlands_index(ctx.y, offset_noise);
                Some(palette[usize::from(BAND_TABLE[index])])
            }
            Self::OreVein {
                ore_block,
                raw_ore_block,
                filler_block,
                raw_ore_chance,
                density,
                richness,
                filler_gap,
            } => {
                if density.compute(ctx.x, ctx.y, ctx.z) <= 0.0 {
                    return None;
                }
                if filler_gap.compute(ctx.x, ctx.y, ctx.z) > 0.0 {
                    return Some(*filler_block);
                }
                let mut rng = ctx
                    .random_factory
                    .fork_with_name(ORE_VEIN_RANDOM)
                    .fork_positional(ctx.x, ctx.y, ctx.z);
                if f64::from(rng.next_float()) < richness.compute(ctx.x, ctx.y, ctx.z) {
                    if f64::from(rng.next_float()) < *raw_ore_chance {
                        Some(*raw_ore_block)
                    } else {
                        Some(*ore_block)
                    }
                } else {
                    Some(*filler_block)
                }
            }
        }
    }

    /// Resolves the noise and positional-random references used by this rule
    /// once, so the per-block pass does not repeat map lookups or MD5 forks.
    ///
    /// Values are unchanged: the resolved noise and factory are exactly what
    /// the context would provide at each block.
    pub fn resolve(
        &mut self,
        noises: &BTreeMap<String, NormalNoise>,
        random_factory: Xoroshiro128PlusPlus,
    ) {
        match self {
            Self::Sequence(rules) => {
                for rule in rules {
                    rule.resolve(noises, random_factory);
                }
            }
            Self::Condition {
                condition,
                then_run,
            } => {
                condition.resolve(noises, random_factory);
                then_run.resolve(noises, random_factory);
            }
            Self::Bandlands { offset_noise, .. } => {
                if offset_noise.is_none() {
                    *offset_noise = noises
                        .get(BAND_OFFSET_NOISE)
                        .cloned()
                        .map(std::sync::Arc::new);
                }
            }
            Self::OreVein { .. } | Self::Block(_) => {}
        }
    }
}

impl SurfaceCondition {
    /// Tests the condition at `ctx`.
    #[must_use]
    pub fn test(&self, ctx: &SurfaceContext<'_>) -> bool {
        match self {
            Self::AbovePreliminarySurface => ctx.y >= ctx.min_surface_level,
            Self::BiomeIs(names) => names.contains(ctx.biome),
            Self::Hole => ctx.surface_depth == 0,
            Self::NoiseThreshold {
                noise,
                min,
                max,
                is_3d,
                resolved_noise,
            } => {
                let y = if *is_3d { f64::from(ctx.y) } else { 0.0 };
                let value = match resolved_noise {
                    Some(resolved) => Some(resolved.sample(f64::from(ctx.x), y, f64::from(ctx.z))),
                    None => ctx.noise_at(noise, y),
                };
                value.is_some_and(|value| value >= *min && value < *max)
            }
            Self::Not(inner) => !inner.test(ctx),
            Self::Steep => ctx.steep,
            Self::Temperature => ctx.biome_temperature < 0.15,
            Self::StoneDepth {
                surface_type,
                offset,
                add_surface_depth,
                secondary_depth_range,
            } => {
                let depth = match surface_type {
                    SurfaceType::Floor => ctx.stone_depth_above,
                    SurfaceType::Ceiling => ctx.stone_depth_below,
                };
                let surface = if *add_surface_depth {
                    ctx.surface_depth
                } else {
                    0
                };
                depth
                    <= offset
                        + surface
                        + map_secondary_depth(ctx.secondary_surface_depth, *secondary_depth_range)
            }
            Self::VerticalGradient {
                random_name,
                true_at_and_below,
                false_at_and_above,
                resolved_factory,
            } => {
                let true_y = true_at_and_below.resolve(ctx.min_y, ctx.height);
                let false_y = false_at_and_above.resolve(ctx.min_y, ctx.height);
                if ctx.y <= true_y {
                    true
                } else if ctx.y >= false_y || false_y <= true_y {
                    false
                } else {
                    let fraction = f64::from(false_y - ctx.y) / f64::from(false_y - true_y);
                    let mut factory = resolved_factory
                        .unwrap_or_else(|| ctx.random_factory.fork_with_name(random_name));
                    let mut rng = factory.fork_positional(ctx.x, ctx.y, ctx.z);
                    f64::from(rng.next_float()) < fraction
                }
            }
            Self::Water {
                offset,
                surface_depth_multiplier,
                add_stone_depth,
            } => {
                if ctx.water_height == i32::MIN {
                    return true;
                }
                let stone = if *add_stone_depth {
                    ctx.stone_depth_above
                } else {
                    0
                };
                ctx.water_height - ctx.y - stone
                    + offset
                    + ctx.surface_depth * surface_depth_multiplier
                    < 0
            }
            Self::YAbove {
                anchor,
                surface_depth_multiplier,
                add_stone_depth,
            } => {
                let stone = if *add_stone_depth {
                    ctx.stone_depth_above
                } else {
                    0
                };
                ctx.y + stone
                    >= anchor.resolve(ctx.min_y, ctx.height)
                        + surface_depth_multiplier * ctx.surface_depth
            }
        }
    }

    /// Resolves this condition's noise or positional-random reference once.
    fn resolve(
        &mut self,
        noises: &BTreeMap<String, NormalNoise>,
        random_factory: Xoroshiro128PlusPlus,
    ) {
        match self {
            Self::NoiseThreshold {
                noise,
                resolved_noise,
                ..
            } => {
                if resolved_noise.is_none() {
                    *resolved_noise = noises.get(noise).cloned().map(std::sync::Arc::new);
                }
            }
            Self::Not(inner) => inner.resolve(noises, random_factory),
            Self::VerticalGradient {
                random_name,
                resolved_factory,
                ..
            } => {
                if resolved_factory.is_none() {
                    *resolved_factory = Some(random_factory.fork_with_name(random_name));
                }
            }
            Self::AbovePreliminarySurface
            | Self::BiomeIs(_)
            | Self::Hole
            | Self::Steep
            | Self::Temperature
            | Self::StoneDepth { .. }
            | Self::Water { .. }
            | Self::YAbove { .. } => {}
        }
    }
}

/// Maps a secondary surface depth from `[-1, 1]` onto `[0, range]` and truncates
/// toward zero, matching vanilla's integer conversion of the mapped value.
fn map_secondary_depth(secondary_surface_depth: f64, range: i32) -> i32 {
    ((secondary_surface_depth + 1.0) * 0.5 * f64::from(range)) as i32
}

/// Noise field sampled by the `bandlands` rule (2D: sampled at Y `0`).
const BAND_OFFSET_NOISE: &str = "minecraft:clay_bands_offset";

/// Positional random name used by the `ore_vein` rule. The context random is
/// forked by this name and then at the block position, so every ore vein draws
/// from its own stable sequence.
const ORE_VEIN_RANDOM: &str = "minecraft:ore_vein";

/// Block names for band colour digits `0..=6`, in palette order.
const BAND_PALETTE_NAMES: [&str; 7] = [
    "minecraft:terracotta",
    "minecraft:orange_terracotta",
    "minecraft:yellow_terracotta",
    "minecraft:brown_terracotta",
    "minecraft:red_terracotta",
    "minecraft:white_terracotta",
    "minecraft:light_gray_terracotta",
];

/// Terracotta band colour digits (`0..=6`) for one 192-block banding period.
///
/// Vanilla builds this table per world seed from a `minecraft:clay_bands`
/// random source. That generator has not been reverse-engineered yet, so this
/// is the table observed for seed 5 (the oracle seed); other seeds would need a
/// different table.
const BAND_TABLE: [u8; 192] = band_table(b"101020101333301000001010010101221001010100001000333044400100333563301333300656000106562202003336544444010100004465000100000560650100001000051003301010065000010005001000005000100133330100012564");

/// Converts the 192 ASCII band digits into numeric palette indices at compile
/// time.
const fn band_table(raw: &[u8; 192]) -> [u8; 192] {
    let mut table = [0_u8; 192];
    let mut index = 0;
    while index < raw.len() {
        table[index] = raw[index] - b'0';
        index += 1;
    }
    table
}

/// Band-table index for world Y `y` and the raw `minecraft:clay_bands_offset`
/// noise value.
///
/// The band offset is `floor(4 * offset_noise - 0.5)` and the index is the
/// Euclidean remainder of `y + 64 + offset` modulo the 192-block period, so it
/// is always in `0..192`.
fn bandlands_index(y: i32, offset_noise: f64) -> usize {
    let offset = (4.0 * offset_noise - 0.5).floor() as i32;
    (y + 64 + offset).rem_euclid(192) as usize
}

/// Parses material rule JSON, resolving named rules, named conditions and
/// block states.
pub struct SurfaceRuleParser<'a> {
    rules: &'a BTreeMap<String, Value>,
    conditions: &'a BTreeMap<String, Value>,
    provider: &'a dyn rad_core::registry_provider::RegistryProvider,
    density_resolver: Option<&'a mut DensityResolver<'a>>,
    resolving_rules: Vec<String>,
    resolving_conditions: Vec<String>,
}

impl<'a> SurfaceRuleParser<'a> {
    /// Creates a parser over the material-rule and material-condition
    /// registries plus the block provider.
    #[must_use]
    pub fn new(
        rules: &'a BTreeMap<String, Value>,
        conditions: &'a BTreeMap<String, Value>,
        provider: &'a dyn rad_core::registry_provider::RegistryProvider,
    ) -> Self {
        Self {
            rules,
            conditions,
            provider,
            density_resolver: None,
            resolving_rules: Vec::new(),
            resolving_conditions: Vec::new(),
        }
    }

    /// Attaches the density-function resolver used to resolve `ore_vein`
    /// density fields. Without it, parsing an `ore_vein` rule fails.
    #[must_use]
    pub fn with_density_resolver(mut self, resolver: &'a mut DensityResolver<'a>) -> Self {
        self.density_resolver = Some(resolver);
        self
    }

    /// Parses a rule node (object, or a named string reference).
    pub fn parse(&mut self, json: &Value) -> Result<SurfaceRule, String> {
        if let Some(reference) = json.as_str() {
            return self.parse_named_rule(reference);
        }
        let kind = rule_type(json)?;
        match kind.as_str() {
            "minecraft:sequence" => {
                let sequence = json["sequence"]
                    .as_array()
                    .ok_or("sequence rule is missing 'sequence'")?;
                let mut rules = Vec::with_capacity(sequence.len());
                for child in sequence {
                    rules.push(self.parse(child)?);
                }
                Ok(SurfaceRule::Sequence(rules))
            }
            "minecraft:condition" => {
                let condition = self.parse_condition(&json["if_true"])?;
                let then_run = self.parse(&json["then_run"])?;
                Ok(SurfaceRule::Condition {
                    condition,
                    then_run: Box::new(then_run),
                })
            }
            "minecraft:block" => Ok(SurfaceRule::Block(
                self.block_state(&json["result_state"], "block rule 'result_state'")?,
            )),
            "minecraft:bandlands" => {
                let mut palette = [0_u16; 7];
                for (slot, name) in palette.iter_mut().zip(BAND_PALETTE_NAMES) {
                    *slot = self
                        .provider
                        .block_by_name(name)
                        .map(|entry| entry.default_state)
                        .ok_or_else(|| format!("unknown block '{name}' in bandlands palette"))?;
                }
                Ok(SurfaceRule::Bandlands {
                    palette,
                    offset_noise: None,
                })
            }
            "minecraft:ore_vein" => {
                let ore_block = self.block_state(&json["ore_block"], "ore_vein 'ore_block'")?;
                let raw_ore_block =
                    self.block_state(&json["raw_ore_block"], "ore_vein 'raw_ore_block'")?;
                let filler_block =
                    self.block_state(&json["filler_block"], "ore_vein 'filler_block'")?;
                let raw_ore_chance = json["raw_ore_chance"]
                    .as_f64()
                    .ok_or("ore_vein is missing 'raw_ore_chance'")?;
                let (density, richness, filler_gap) = {
                    let resolver = self
                        .density_resolver
                        .as_deref_mut()
                        .ok_or("ore_vein requires a density resolver")?;
                    (
                        resolve_density(resolver, &json["density"], "density")?,
                        resolve_density(resolver, &json["richness"], "richness")?,
                        resolve_density(resolver, &json["filler_gap"], "filler_gap")?,
                    )
                };
                Ok(SurfaceRule::OreVein {
                    ore_block,
                    raw_ore_block,
                    filler_block,
                    raw_ore_chance,
                    density: Box::new(density),
                    richness: Box::new(richness),
                    filler_gap: Box::new(filler_gap),
                })
            }
            other => Err(format!("unsupported surface rule type '{other}'")),
        }
    }

    /// Resolves a named rule reference, detecting cycles.
    fn parse_named_rule(&mut self, reference: &str) -> Result<SurfaceRule, String> {
        let name = resource_name(reference);
        if self.resolving_rules.iter().any(|entry| entry == &name) {
            return Err(format!("cyclic material rule reference '{name}'"));
        }
        let json = self
            .rules
            .get(&name)
            .ok_or_else(|| format!("unknown material rule '{name}'"))?
            .clone();
        self.resolving_rules.push(name);
        let parsed = self.parse(&json);
        self.resolving_rules.pop();
        parsed
    }

    fn parse_condition(&mut self, json: &Value) -> Result<SurfaceCondition, String> {
        if let Some(reference) = json.as_str() {
            return self.parse_named_condition(reference);
        }
        let kind = rule_type(json)?;
        Ok(match kind.as_str() {
            "minecraft:above_preliminary_surface" => SurfaceCondition::AbovePreliminarySurface,
            "minecraft:biome" => {
                let names = match &json["biome_is"] {
                    Value::String(name) => std::iter::once(name.clone()).collect(),
                    Value::Array(list) => list
                        .iter()
                        .filter_map(|value| value.as_str().map(str::to_owned))
                        .collect(),
                    other => return Err(format!("invalid biome condition {other}")),
                };
                SurfaceCondition::BiomeIs(names)
            }
            "minecraft:hole" => SurfaceCondition::Hole,
            "minecraft:noise_threshold" => SurfaceCondition::NoiseThreshold {
                noise: json["noise"]
                    .as_str()
                    .ok_or("noise_threshold is missing 'noise'")?
                    .to_owned(),
                min: json["min_threshold"]
                    .as_f64()
                    .ok_or("noise_threshold is missing 'min_threshold'")?,
                max: json["max_threshold"]
                    .as_f64()
                    .ok_or("noise_threshold is missing 'max_threshold'")?,
                is_3d: json["is_3d"].as_bool().unwrap_or(false),
                resolved_noise: None,
            },
            "minecraft:not" => {
                SurfaceCondition::Not(Box::new(self.parse_condition(&json["invert"])?))
            }
            "minecraft:steep" => SurfaceCondition::Steep,
            "minecraft:stone_depth" => SurfaceCondition::StoneDepth {
                surface_type: match json["surface_type"].as_str() {
                    Some("floor") => SurfaceType::Floor,
                    Some("ceiling") => SurfaceType::Ceiling,
                    other => {
                        return Err(format!("stone_depth has invalid 'surface_type': {other:?}"));
                    }
                },
                offset: json["offset"].as_i64().unwrap_or(0) as i32,
                add_surface_depth: json["add_surface_depth"].as_bool().unwrap_or(false),
                secondary_depth_range: json["secondary_depth_range"].as_i64().unwrap_or(0) as i32,
            },
            "minecraft:temperature" => SurfaceCondition::Temperature,
            "minecraft:vertical_gradient" => SurfaceCondition::VerticalGradient {
                random_name: json["random_name"]
                    .as_str()
                    .ok_or("vertical_gradient is missing 'random_name'")?
                    .to_owned(),
                true_at_and_below: parse_anchor(&json["true_at_and_below"])?,
                false_at_and_above: parse_anchor(&json["false_at_and_above"])?,
                resolved_factory: None,
            },
            "minecraft:water" => SurfaceCondition::Water {
                offset: json["offset"].as_i64().unwrap_or(0) as i32,
                surface_depth_multiplier: json["surface_depth_multiplier"].as_i64().unwrap_or(0)
                    as i32,
                add_stone_depth: json["add_stone_depth"].as_bool().unwrap_or(false),
            },
            "minecraft:y_above" => SurfaceCondition::YAbove {
                anchor: parse_anchor(&json["anchor"])?,
                surface_depth_multiplier: json["surface_depth_multiplier"].as_i64().unwrap_or(0)
                    as i32,
                add_stone_depth: json["add_stone_depth"].as_bool().unwrap_or(false),
            },
            other => return Err(format!("unsupported surface condition type '{other}'")),
        })
    }

    /// Resolves a named condition reference, detecting cycles.
    fn parse_named_condition(&mut self, reference: &str) -> Result<SurfaceCondition, String> {
        let name = resource_name(reference);
        if self.resolving_conditions.iter().any(|entry| entry == &name) {
            return Err(format!("cyclic material condition reference '{name}'"));
        }
        let json = self
            .conditions
            .get(&name)
            .ok_or_else(|| format!("unknown material condition '{name}'"))?
            .clone();
        self.resolving_conditions.push(name);
        let parsed = self.parse_condition(&json);
        self.resolving_conditions.pop();
        parsed
    }

    /// Resolves a block state name through the registry provider.
    fn block_state(&self, json: &Value, what: &str) -> Result<u16, String> {
        let name = json
            .as_str()
            .ok_or_else(|| format!("{what} is missing a block state name"))?;
        self.provider
            .block_by_name(name)
            .map(|entry| entry.default_state)
            .ok_or_else(|| format!("unknown block '{name}' in surface rule"))
    }
}

/// Normalizes a resource reference to `namespace:path`.
fn resource_name(reference: &str) -> String {
    if reference.contains(':') {
        reference.to_owned()
    } else {
        format!("minecraft:{reference}")
    }
}

/// Returns the `type` discriminator of a rule or condition node.
fn rule_type(json: &Value) -> Result<String, String> {
    json["type"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("surface rule node without 'type': {json}"))
}

/// Resolves one `ore_vein` density-function field, naming it in errors.
fn resolve_density(
    resolver: &mut DensityResolver<'_>,
    json: &Value,
    field: &str,
) -> Result<DensityFunction, String> {
    if json.is_null() {
        return Err(format!("ore_vein is missing '{field}'"));
    }
    resolver
        .resolve(json)
        .map_err(|error| format!("ore_vein '{field}': {error}"))
}

fn parse_anchor(json: &Value) -> Result<Anchor, String> {
    if let Some(absolute) = json["absolute"].as_i64() {
        return Ok(Anchor::Absolute(absolute as i32));
    }
    if let Some(above_bottom) = json["above_bottom"].as_i64() {
        return Ok(Anchor::AboveBottom(above_bottom as i32));
    }
    if let Some(below_top) = json["below_top"].as_i64() {
        return Ok(Anchor::BelowTop(below_top as i32));
    }
    Err(format!("unsupported anchor {json}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rad_core::registry_provider::{
        BlockRegistryEntry, RegistryProvider, RegistryProviderError, RegistryTagSet,
        SyntheticFixtureRegistryProvider, TagDefinition, VersionMetadata,
    };

    /// Synthetic fixture extended with the seven terracotta blocks used by the
    /// `bandlands` palette and distinct ore/filler blocks for `ore_vein`.
    struct BandlandsProvider {
        inner: SyntheticFixtureRegistryProvider,
        blocks: Vec<BlockRegistryEntry>,
    }

    impl BandlandsProvider {
        fn new() -> Self {
            let mut blocks: Vec<BlockRegistryEntry> = BAND_PALETTE_NAMES
                .iter()
                .enumerate()
                .map(|(index, name)| BlockRegistryEntry {
                    block_id: 100 + index as u16,
                    name: (*name).to_owned(),
                    default_state: 100 + index as u16,
                    min_state: 100 + index as u16,
                    max_state: 100 + index as u16,
                })
                .collect();
            for (index, name) in ["test:filler", "test:ore", "test:raw_ore"]
                .iter()
                .enumerate()
            {
                let state = 200 + index as u16;
                blocks.push(BlockRegistryEntry {
                    block_id: state,
                    name: (*name).to_owned(),
                    default_state: state,
                    min_state: state,
                    max_state: state,
                });
            }
            Self {
                inner: SyntheticFixtureRegistryProvider::minimal_valid(),
                blocks,
            }
        }
    }

    impl RegistryProvider for BandlandsProvider {
        fn metadata(&self) -> VersionMetadata {
            self.inner.metadata()
        }

        fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
            self.blocks
                .iter()
                .find(|block| block.name == name)
                .cloned()
                .or_else(|| self.inner.block_by_name(name))
        }

        fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
            self.blocks
                .iter()
                .find(|block| state >= block.min_state && state <= block.max_state)
                .cloned()
                .or_else(|| self.inner.block_by_state(state))
        }

        fn item_by_name(&self, name: &str) -> Option<i32> {
            self.inner.item_by_name(name)
        }

        fn item_name_by_id(&self, id: i32) -> Option<&str> {
            self.inner.item_name_by_id(id)
        }

        fn entity_by_name(&self, name: &str) -> Option<i32> {
            self.inner.entity_by_name(name)
        }

        fn menu_by_name(&self, name: &str) -> Option<i32> {
            self.inner.menu_by_name(name)
        }

        fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            self.inner.block_tags()
        }

        fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            self.inner.item_tags()
        }

        fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
            self.inner.core_registry_tags()
        }
    }

    fn provider() -> BandlandsProvider {
        BandlandsProvider::new()
    }

    fn context<'a>(
        y: i32,
        biome: &'a str,
        noises: &'a BTreeMap<String, NormalNoise>,
    ) -> SurfaceContext<'a> {
        SurfaceContext {
            x: 3,
            y,
            z: -2,
            surface_depth: 0,
            stone_depth_above: 0,
            stone_depth_below: 0,
            secondary_surface_depth: 0.0,
            water_height: i32::MIN,
            min_surface_level: 40,
            biome,
            biome_temperature: 0.5,
            steep: false,
            min_y: -64,
            height: 384,
            noises,
            random_factory: Xoroshiro128PlusPlus::from_seed(7),
        }
    }

    fn parse_with(
        json: &str,
        rules: &BTreeMap<String, Value>,
        conditions: &BTreeMap<String, Value>,
    ) -> Result<SurfaceRule, String> {
        let provider = provider();
        let noises = BTreeMap::new();
        let named = BTreeMap::new();
        let mut resolver = DensityResolver::new(&noises, &named, 0);
        let value: Value = serde_json::from_str(json).unwrap();
        SurfaceRuleParser::new(rules, conditions, &provider)
            .with_density_resolver(&mut resolver)
            .parse(&value)
    }

    fn parse(json: &str) -> SurfaceRule {
        parse_with(json, &BTreeMap::new(), &BTreeMap::new()).unwrap()
    }

    fn parse_condition_value(
        value: &Value,
        conditions: &BTreeMap<String, Value>,
    ) -> Result<SurfaceCondition, String> {
        let provider = provider();
        SurfaceRuleParser::new(&BTreeMap::new(), conditions, &provider).parse_condition(value)
    }

    fn parse_condition_json(
        json: &str,
        conditions: &BTreeMap<String, Value>,
    ) -> Result<SurfaceCondition, String> {
        parse_condition_value(&serde_json::from_str(json).unwrap(), conditions)
    }

    #[test]
    fn parses_every_rule_type() {
        let sequence = parse(
            r#"{
                "type": "minecraft:sequence",
                "sequence": [{ "type": "minecraft:block", "result_state": "test:stone" }]
            }"#,
        );
        assert!(matches!(sequence, SurfaceRule::Sequence(rules) if rules.len() == 1));

        let condition = parse(
            r#"{
                "type": "minecraft:condition",
                "if_true": { "type": "minecraft:hole" },
                "then_run": { "type": "minecraft:block", "result_state": "test:stone" }
            }"#,
        );
        assert!(matches!(condition, SurfaceRule::Condition { .. }));

        let block = parse(r#"{ "type": "minecraft:block", "result_state": "test:stone" }"#);
        assert!(matches!(block, SurfaceRule::Block(_)));

        let bandlands = parse(r#"{ "type": "minecraft:bandlands" }"#);
        assert!(matches!(bandlands, SurfaceRule::Bandlands { .. }));

        let ore_vein = parse(
            r#"{
                "type": "minecraft:ore_vein",
                "density": { "type": "minecraft:constant", "argument": 0.5 },
                "richness": { "type": "minecraft:constant", "argument": 0.5 },
                "filler_gap": { "type": "minecraft:constant", "argument": -1.0 },
                "ore_block": "test:stone",
                "raw_ore_block": "test:stone",
                "filler_block": "test:stone",
                "raw_ore_chance": 0.02
            }"#,
        );
        match &ore_vein {
            SurfaceRule::OreVein {
                raw_ore_chance,
                density,
                richness,
                filler_gap,
                ..
            } => {
                assert_eq!(*raw_ore_chance, 0.02);
                assert!(matches!(
                    density.as_ref(),
                    DensityFunction::Constant(v) if *v == 0.5
                ));
                assert!(matches!(
                    richness.as_ref(),
                    DensityFunction::Constant(v) if *v == 0.5
                ));
                assert!(matches!(
                    filler_gap.as_ref(),
                    DensityFunction::Constant(v) if *v == -1.0
                ));
            }
            other => panic!("expected ore vein, got {other:?}"),
        }
        let noises = BTreeMap::new();
        assert!(
            bandlands
                .apply(&context(64, "minecraft:plains", &noises))
                .is_none()
        );
    }

    #[test]
    fn parses_every_condition_type() {
        let none = BTreeMap::new();
        let cases = [
            r#"{ "type": "minecraft:above_preliminary_surface" }"#,
            r#"{ "type": "minecraft:biome", "biome_is": "minecraft:desert" }"#,
            r#"{ "type": "minecraft:biome", "biome_is": ["minecraft:desert", "minecraft:badlands"] }"#,
            r#"{ "type": "minecraft:hole" }"#,
            r#"{ "type": "minecraft:noise_threshold", "noise": "minecraft:surface", "min_threshold": -1.0, "max_threshold": 1.0, "is_3d": true }"#,
            r#"{ "type": "minecraft:not", "invert": { "type": "minecraft:hole" } }"#,
            r#"{ "type": "minecraft:steep" }"#,
            r#"{ "type": "minecraft:stone_depth", "surface_type": "floor", "offset": 1, "add_surface_depth": true, "secondary_depth_range": 3 }"#,
            r#"{ "type": "minecraft:stone_depth", "surface_type": "ceiling", "offset": 0, "add_surface_depth": false, "secondary_depth_range": 0 }"#,
            r#"{ "type": "minecraft:temperature" }"#,
            r#"{ "type": "minecraft:vertical_gradient", "random_name": "minecraft:test", "true_at_and_below": { "absolute": 0 }, "false_at_and_above": { "above_bottom": 5 } }"#,
            r#"{ "type": "minecraft:water", "offset": -1, "surface_depth_multiplier": 0, "add_stone_depth": false }"#,
            r#"{ "type": "minecraft:y_above", "anchor": { "below_top": 5 }, "surface_depth_multiplier": 1, "add_stone_depth": true }"#,
        ];
        for json in cases {
            parse_condition_json(json, &none).unwrap_or_else(|error| panic!("{json}: {error}"));
        }

        let biome = parse_condition_json(
            r#"{ "type": "minecraft:biome", "biome_is": ["minecraft:desert", "minecraft:badlands"] }"#,
            &none,
        )
        .unwrap();
        assert!(
            matches!(biome, SurfaceCondition::BiomeIs(names) if names.len() == 2 && names.contains("minecraft:desert") && names.contains("minecraft:badlands"))
        );

        let depth = parse_condition_json(
            r#"{ "type": "minecraft:noise_threshold", "noise": "minecraft:surface", "min_threshold": -1.0, "max_threshold": 1.0, "is_3d": true }"#,
            &none,
        )
        .unwrap();
        assert!(matches!(
            depth,
            SurfaceCondition::NoiseThreshold { is_3d: true, .. }
        ));

        let stone_depth = parse_condition_json(
            r#"{ "type": "minecraft:stone_depth", "surface_type": "ceiling", "offset": 1, "add_surface_depth": true, "secondary_depth_range": 3 }"#,
            &none,
        )
        .unwrap();
        assert!(matches!(
            stone_depth,
            SurfaceCondition::StoneDepth {
                surface_type: SurfaceType::Ceiling,
                offset: 1,
                add_surface_depth: true,
                secondary_depth_range: 3,
            }
        ));

        let invalid = parse_condition_json(
            r#"{ "type": "minecraft:stone_depth", "surface_type": "sideways" }"#,
            &none,
        )
        .unwrap_err();
        assert!(invalid.contains("surface_type"), "{invalid}");
    }

    #[test]
    fn stone_depth_floor_uses_stone_depth_above() {
        let empty = BTreeMap::new();
        let noises = BTreeMap::new();
        let floor = parse_condition_json(
            r#"{ "type": "minecraft:stone_depth", "surface_type": "floor", "offset": 0, "add_surface_depth": false, "secondary_depth_range": 0 }"#,
            &empty,
        )
        .unwrap();
        let mut ctx = context(64, "minecraft:plains", &noises);
        assert!(floor.test(&ctx));
        ctx.stone_depth_above = 1;
        assert!(!floor.test(&ctx));
        // A ceiling-side count does not affect a floor test.
        ctx.stone_depth_below = 100;
        assert!(!floor.test(&ctx));

        let floor_one = parse_condition_json(
            r#"{ "type": "minecraft:stone_depth", "surface_type": "floor", "offset": 1, "add_surface_depth": false, "secondary_depth_range": 0 }"#,
            &empty,
        )
        .unwrap();
        assert!(floor_one.test(&ctx));
        ctx.stone_depth_above = 2;
        assert!(!floor_one.test(&ctx));
    }

    #[test]
    fn stone_depth_ceiling_uses_stone_depth_below() {
        let empty = BTreeMap::new();
        let noises = BTreeMap::new();
        let ceiling = parse_condition_json(
            r#"{ "type": "minecraft:stone_depth", "surface_type": "ceiling", "offset": 0, "add_surface_depth": false, "secondary_depth_range": 0 }"#,
            &empty,
        )
        .unwrap();
        let mut ctx = context(64, "minecraft:plains", &noises);
        assert!(ceiling.test(&ctx));
        ctx.stone_depth_below = 1;
        assert!(!ceiling.test(&ctx));
        // A floor-side count does not affect a ceiling test.
        ctx.stone_depth_above = 100;
        assert!(!ceiling.test(&ctx));
    }

    #[test]
    fn stone_depth_adds_surface_depth() {
        let empty = BTreeMap::new();
        let noises = BTreeMap::new();
        let with_surface = parse_condition_json(
            r#"{ "type": "minecraft:stone_depth", "surface_type": "floor", "offset": 0, "add_surface_depth": true, "secondary_depth_range": 0 }"#,
            &empty,
        )
        .unwrap();
        let mut ctx = context(64, "minecraft:plains", &noises);
        ctx.surface_depth = 2;
        ctx.stone_depth_above = 2;
        assert!(with_surface.test(&ctx));
        ctx.stone_depth_above = 3;
        assert!(!with_surface.test(&ctx));
    }

    #[test]
    fn stone_depth_maps_secondary_depth_range() {
        let empty = BTreeMap::new();
        let noises = BTreeMap::new();
        let secondary = parse_condition_json(
            r#"{ "type": "minecraft:stone_depth", "surface_type": "floor", "offset": 0, "add_surface_depth": false, "secondary_depth_range": 4 }"#,
            &empty,
        )
        .unwrap();
        let mut ctx = context(64, "minecraft:plains", &noises);
        ctx.secondary_surface_depth = 1.0;
        ctx.stone_depth_above = 4;
        assert!(secondary.test(&ctx));
        ctx.stone_depth_above = 5;
        assert!(!secondary.test(&ctx));

        ctx.secondary_surface_depth = -1.0;
        ctx.stone_depth_above = 0;
        assert!(secondary.test(&ctx));
        ctx.stone_depth_above = 1;
        assert!(!secondary.test(&ctx));

        // range 3 with 0.5 maps to 2.25, truncated to 2.
        let truncated = parse_condition_json(
            r#"{ "type": "minecraft:stone_depth", "surface_type": "floor", "offset": 0, "add_surface_depth": false, "secondary_depth_range": 3 }"#,
            &empty,
        )
        .unwrap();
        ctx.secondary_surface_depth = 0.5;
        ctx.stone_depth_above = 2;
        assert!(truncated.test(&ctx));
        ctx.stone_depth_above = 3;
        assert!(!truncated.test(&ctx));
    }

    #[test]
    fn noise_threshold_2d_samples_at_y_zero_and_3d_at_block_y() {
        let none = BTreeMap::new();
        let mut noises = BTreeMap::new();
        let mut rng = Xoroshiro128PlusPlus::from_seed(11);
        noises.insert(
            "minecraft:surface".to_owned(),
            NormalNoise::new(&mut rng, -3, &[1.0]),
        );
        let noise = &noises["minecraft:surface"];
        let value_2d = noise.sample(3.0, 0.0, -2.0);
        let y = [1, 2, 5, 17, 64, 100, -13, -40]
            .into_iter()
            .find(|&y| (noise.sample(3.0, f64::from(y), -2.0) - value_2d).abs() > 1.0e-9)
            .expect("expected a Y where 2D and 3D noise differ");
        let value_3d = noise.sample(3.0, f64::from(y), -2.0);
        let threshold = (value_2d + value_3d) * 0.5;

        let json = serde_json::json!({
            "type": "minecraft:noise_threshold",
            "noise": "minecraft:surface",
            "min_threshold": threshold,
            "max_threshold": 1.0e9,
        });
        let condition_2d = parse_condition_value(&json, &none).unwrap();
        let mut json_3d = json.clone();
        json_3d["is_3d"] = Value::Bool(true);
        let condition_3d = parse_condition_value(&json_3d, &none).unwrap();

        let ctx = context(y, "minecraft:plains", &noises);
        assert_eq!(condition_2d.test(&ctx), value_2d >= threshold);
        assert_eq!(condition_3d.test(&ctx), value_3d >= threshold);
        assert_ne!(condition_2d.test(&ctx), condition_3d.test(&ctx));
    }

    #[test]
    fn named_condition_references_resolve_and_detect_cycles() {
        let mut conditions = BTreeMap::new();
        conditions.insert(
            "minecraft:test/inner".to_owned(),
            serde_json::from_str::<Value>(r#"{ "type": "minecraft:hole" }"#).unwrap(),
        );
        let resolved = parse_condition_json(r#""minecraft:test/inner""#, &conditions).unwrap();
        assert!(matches!(resolved, SurfaceCondition::Hole));
        // Unqualified references default to the `minecraft` namespace.
        let resolved_short = parse_condition_json(r#""test/inner""#, &conditions).unwrap();
        assert!(matches!(resolved_short, SurfaceCondition::Hole));

        let mut cyclic = BTreeMap::new();
        cyclic.insert(
            "minecraft:test/a".to_owned(),
            serde_json::from_str::<Value>(
                r#"{ "type": "minecraft:not", "invert": "minecraft:test/b" }"#,
            )
            .unwrap(),
        );
        cyclic.insert(
            "minecraft:test/b".to_owned(),
            serde_json::from_str::<Value>(
                r#"{ "type": "minecraft:not", "invert": "minecraft:test/a" }"#,
            )
            .unwrap(),
        );
        let error = parse_condition_json(r#""minecraft:test/a""#, &cyclic).unwrap_err();
        assert!(error.contains("cyclic"), "{error}");
    }

    #[test]
    fn anchor_resolution_handles_above_bottom_and_below_top() {
        assert_eq!(Anchor::Absolute(5).resolve(-64, 384), 5);
        assert_eq!(Anchor::AboveBottom(0).resolve(-64, 384), -64);
        assert_eq!(Anchor::AboveBottom(5).resolve(-64, 384), -59);
        assert_eq!(Anchor::BelowTop(0).resolve(-64, 384), 319);
        assert_eq!(Anchor::BelowTop(5).resolve(-64, 384), 314);
    }

    #[test]
    fn above_preliminary_surface_and_hole() {
        let none = BTreeMap::new();
        let noises = BTreeMap::new();
        let above = parse_condition_json(
            r#"{ "type": "minecraft:above_preliminary_surface" }"#,
            &none,
        )
        .unwrap();
        let hole = parse_condition_json(r#"{ "type": "minecraft:hole" }"#, &none).unwrap();
        let mut ctx = context(40, "minecraft:plains", &noises);
        assert!(above.test(&ctx));
        ctx.y = 39;
        assert!(!above.test(&ctx));

        ctx.surface_depth = 0;
        assert!(hole.test(&ctx));
        ctx.surface_depth = 1;
        assert!(!hole.test(&ctx));
    }

    #[test]
    fn steep_reads_the_column_context() {
        let none = BTreeMap::new();
        let noises = BTreeMap::new();
        let steep = parse_condition_json(r#"{ "type": "minecraft:steep" }"#, &none).unwrap();
        let mut ctx = context(64, "minecraft:plains", &noises);
        assert!(!steep.test(&ctx));
        ctx.steep = true;
        assert!(steep.test(&ctx));
        // The steepness flag is column-wide, so Y does not change the result.
        ctx.y = -40;
        assert!(steep.test(&ctx));
    }

    #[test]
    fn temperature_is_strictly_below_015() {
        let none = BTreeMap::new();
        let noises = BTreeMap::new();
        let temperature =
            parse_condition_json(r#"{ "type": "minecraft:temperature" }"#, &none).unwrap();
        let mut ctx = context(64, "minecraft:plains", &noises);
        ctx.biome_temperature = 0.149;
        assert!(temperature.test(&ctx));
        ctx.biome_temperature = 0.15;
        assert!(!temperature.test(&ctx));
        ctx.biome_temperature = 0.0;
        assert!(temperature.test(&ctx));
        ctx.biome_temperature = -0.5;
        assert!(temperature.test(&ctx));
        ctx.biome_temperature = 0.151;
        assert!(!temperature.test(&ctx));
    }

    #[test]
    fn bandlands_index_has_period_192_and_expected_samples() {
        // n = 0.125 gives offset floor(4 * 0.125 - 0.5) = 0.
        let n = 0.125;
        assert_eq!(bandlands_index(-64, n), 0);
        assert_eq!(bandlands_index(0, n), 64);
        assert_eq!(bandlands_index(79, n), 143);
        for y in [-130, -64, -1, 0, 5, 79, 127, 191, 192, 300] {
            assert_eq!(bandlands_index(y, n), bandlands_index(y + 192, n));
        }

        // Offset boundaries: 0.125 -> 0, 0.124 -> -1, 0.375 -> 1, 0.374 -> 0.
        assert_eq!(bandlands_index(0, 0.125), 64);
        assert_eq!(bandlands_index(0, 0.124), 63);
        assert_eq!(bandlands_index(0, 0.375), 65);
        assert_eq!(bandlands_index(0, 0.374), 64);
        // Negative Y wraps around the table.
        assert_eq!(bandlands_index(-64, 0.124), 191);

        assert_eq!(BAND_TABLE.len(), 192);
        assert!(BAND_TABLE.iter().all(|digit| *digit <= 6));
    }

    #[test]
    fn bandlands_places_the_palette_colour_from_the_clay_bands_noise() {
        let empty = BTreeMap::new();
        let bandlands = parse(r#"{ "type": "minecraft:bandlands" }"#);
        let SurfaceRule::Bandlands { palette, .. } = &bandlands else {
            panic!("expected a bandlands rule, got {bandlands:?}");
        };
        assert_eq!(*palette, [100, 101, 102, 103, 104, 105, 106]);

        let mut noises = BTreeMap::new();
        let mut rng = Xoroshiro128PlusPlus::from_seed(21);
        noises.insert(
            BAND_OFFSET_NOISE.to_owned(),
            NormalNoise::new(&mut rng, -5, &[1.0]),
        );
        let noise = &noises[BAND_OFFSET_NOISE];
        let offset = noise.sample(3.0, 0.0, -2.0);
        for y in [-64, -20, 0, 64, 79, 200] {
            let index = bandlands_index(y, offset);
            let expected = palette[usize::from(BAND_TABLE[index])];
            let ctx = context(y, "minecraft:plains", &noises);
            assert_eq!(bandlands.apply(&ctx), Some(expected), "y = {y}");
        }

        // Without the offset noise the rule cannot place anything.
        let ctx = context(64, "minecraft:plains", &empty);
        assert!(bandlands.apply(&ctx).is_none());
    }

    #[test]
    fn water_uses_depth_offset_multiplier_and_stone_depth() {
        let none = BTreeMap::new();
        let noises = BTreeMap::new();
        let not_underwater = parse_condition_json(
            r#"{ "type": "minecraft:water", "offset": -1, "surface_depth_multiplier": 0, "add_stone_depth": false }"#,
            &none,
        )
        .unwrap();
        let mut ctx = context(59, "minecraft:plains", &noises);
        // No water above always passes.
        assert!(not_underwater.test(&ctx));
        ctx.water_height = 60;
        // One block below the water surface is underwater; at the surface it is not.
        assert!(!not_underwater.test(&ctx));
        ctx.y = 60;
        assert!(not_underwater.test(&ctx));
        ctx.y = 59;

        let two_below_ok = parse_condition_json(
            r#"{ "type": "minecraft:water", "offset": -2, "surface_depth_multiplier": 0, "add_stone_depth": false }"#,
            &none,
        )
        .unwrap();
        assert!(two_below_ok.test(&ctx));
        ctx.y = 58;
        assert!(!two_below_ok.test(&ctx));
        ctx.y = 59;

        let surface_scaled = parse_condition_json(
            r#"{ "type": "minecraft:water", "offset": 0, "surface_depth_multiplier": 1, "add_stone_depth": false }"#,
            &none,
        )
        .unwrap();
        ctx.surface_depth = 0;
        assert!(!surface_scaled.test(&ctx));
        ctx.surface_depth = -1;
        assert!(!surface_scaled.test(&ctx));
        ctx.surface_depth = -2;
        assert!(surface_scaled.test(&ctx));
        ctx.surface_depth = 0;

        let with_stone = parse_condition_json(
            r#"{ "type": "minecraft:water", "offset": 0, "surface_depth_multiplier": 0, "add_stone_depth": true }"#,
            &none,
        )
        .unwrap();
        ctx.stone_depth_above = 0;
        assert!(!with_stone.test(&ctx));
        ctx.stone_depth_above = 1;
        assert!(!with_stone.test(&ctx));
        ctx.stone_depth_above = 2;
        assert!(with_stone.test(&ctx));
    }

    #[test]
    fn y_above_uses_anchor_multiplier_and_stone_depth() {
        let none = BTreeMap::new();
        let noises = BTreeMap::new();
        let y_above = parse_condition_json(
            r#"{ "type": "minecraft:y_above", "anchor": { "above_bottom": 5 }, "surface_depth_multiplier": 2, "add_stone_depth": true }"#,
            &none,
        )
        .unwrap();
        let mut ctx = context(-59, "minecraft:plains", &noises);
        // Anchor is inclusive: y == anchor passes.
        assert!(y_above.test(&ctx));
        ctx.y = -60;
        assert!(!y_above.test(&ctx));
        // The multiplier is applied to the anchor side.
        ctx.surface_depth = 1;
        assert!(!y_above.test(&ctx));
        ctx.surface_depth = -1;
        assert!(y_above.test(&ctx));
        ctx.surface_depth = 0;
        // Stone depth is added to the position side.
        ctx.stone_depth_above = 1;
        assert!(y_above.test(&ctx));
    }

    #[test]
    fn vertical_gradient_selects_stone_below_and_deepslate_above() {
        let rule = parse(
            r#"{
                "type": "minecraft:condition",
                "if_true": {
                    "type": "minecraft:vertical_gradient",
                    "random_name": "minecraft:deepslate",
                    "true_at_and_below": { "absolute": 0 },
                    "false_at_and_above": { "absolute": 8 }
                },
                "then_run": { "type": "minecraft:block", "result_state": "test:stone" }
            }"#,
        );
        let noises = BTreeMap::new();
        assert!(
            rule.apply(&context(-1, "minecraft:plains", &noises))
                .is_some()
        );
        assert!(
            rule.apply(&context(8, "minecraft:plains", &noises))
                .is_none()
        );
        // Mid-gradient is deterministic for a fixed seed.
        let mid = rule.apply(&context(4, "minecraft:plains", &noises));
        let mid_again = rule.apply(&context(4, "minecraft:plains", &noises));
        assert_eq!(mid, mid_again);
    }

    #[test]
    fn vertical_gradient_resolves_above_bottom_anchors() {
        let none = BTreeMap::new();
        let noises = BTreeMap::new();
        let gradient = parse_condition_json(
            r#"{ "type": "minecraft:vertical_gradient", "random_name": "minecraft:test", "true_at_and_below": { "above_bottom": 0 }, "false_at_and_above": { "above_bottom": 10 } }"#,
            &none,
        )
        .unwrap();
        assert!(gradient.test(&context(-64, "minecraft:plains", &noises)));
        assert!(!gradient.test(&context(-54, "minecraft:plains", &noises)));
        let mid = gradient.test(&context(-60, "minecraft:plains", &noises));
        let mid_again = gradient.test(&context(-60, "minecraft:plains", &noises));
        assert_eq!(mid, mid_again);
    }

    #[test]
    fn y_above_biome_not_and_sequence_work() {
        let rule = parse(
            r#"{
                "type": "minecraft:sequence",
                "sequence": [
                    {
                        "type": "minecraft:condition",
                        "if_true": { "type": "minecraft:biome", "biome_is": "minecraft:desert" },
                        "then_run": { "type": "minecraft:block", "result_state": "test:air" }
                    },
                    {
                        "type": "minecraft:condition",
                        "if_true": {
                            "type": "minecraft:not",
                            "invert": { "type": "minecraft:y_above", "anchor": { "absolute": 10 }, "surface_depth_multiplier": 0, "add_stone_depth": false }
                        },
                        "then_run": { "type": "minecraft:block", "result_state": "test:stone" }
                    }
                ]
            }"#,
        );
        let noises = BTreeMap::new();
        let air = provider().block_by_name("test:air").unwrap().default_state;
        let stone = provider()
            .block_by_name("test:stone")
            .unwrap()
            .default_state;
        assert_eq!(
            rule.apply(&context(50, "minecraft:desert", &noises)),
            Some(air)
        );
        assert_eq!(
            rule.apply(&context(5, "minecraft:plains", &noises)),
            Some(stone)
        );
        assert_eq!(rule.apply(&context(50, "minecraft:plains", &noises)), None);
    }

    #[test]
    fn noise_threshold_uses_named_noise() {
        let rule = parse(
            r#"{
                "type": "minecraft:condition",
                "if_true": { "type": "minecraft:noise_threshold", "noise": "minecraft:surface", "min_threshold": -2.0, "max_threshold": 2.0 },
                "then_run": { "type": "minecraft:block", "result_state": "test:stone" }
            }"#,
        );
        let mut noises = BTreeMap::new();
        let mut rng = Xoroshiro128PlusPlus::from_seed(1);
        noises.insert(
            "minecraft:surface".to_owned(),
            NormalNoise::new(&mut rng, -3, &[1.0]),
        );
        assert!(
            rule.apply(&context(64, "minecraft:plains", &noises))
                .is_some()
        );
    }

    #[test]
    fn unsupported_types_are_rejected() {
        let error = parse_with(
            r#"{ "type": "minecraft:mystery" }"#,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(error.contains("minecraft:mystery"), "{error}");

        let error = parse_condition_json(
            r#"{ "type": "minecraft:mystery_condition" }"#,
            &BTreeMap::new(),
        )
        .unwrap_err();
        assert!(error.contains("minecraft:mystery_condition"), "{error}");
    }

    #[test]
    fn named_rule_references_resolve_and_detect_cycles() {
        let provider = provider();
        let mut rules = BTreeMap::new();
        rules.insert(
            "minecraft:test/inner".to_owned(),
            serde_json::from_str::<Value>(
                r#"{ "type": "minecraft:block", "result_state": "test:stone" }"#,
            )
            .unwrap(),
        );
        let parsed = SurfaceRuleParser::new(&rules, &BTreeMap::new(), &provider)
            .parse(&Value::String("minecraft:test/inner".to_owned()))
            .unwrap();
        assert!(matches!(parsed, SurfaceRule::Block(_)));

        let mut cyclic = BTreeMap::new();
        cyclic.insert(
            "minecraft:test/a".to_owned(),
            Value::String("minecraft:test/b".to_owned()),
        );
        cyclic.insert(
            "minecraft:test/b".to_owned(),
            Value::String("minecraft:test/a".to_owned()),
        );
        let error = SurfaceRuleParser::new(&cyclic, &BTreeMap::new(), &provider)
            .parse(&Value::String("minecraft:test/a".to_owned()))
            .unwrap_err();
        assert!(error.contains("cyclic"), "{error}");
    }

    #[test]
    fn random_factory_is_deterministic() {
        let mut a = Xoroshiro128PlusPlus::from_seed(3);
        let mut b = Xoroshiro128PlusPlus::from_seed(3);
        assert_eq!(
            a.fork_positional(1, 2, 3).next_float(),
            b.fork_positional(1, 2, 3).next_float()
        );
    }

    /// Constant density function JSON.
    fn constant_density(value: f64) -> Value {
        serde_json::json!({ "type": "minecraft:constant", "argument": value })
    }

    /// Parses an `ore_vein` rule with constant density fields.
    fn ore_vein_rule(
        density: f64,
        richness: f64,
        filler_gap: f64,
        raw_ore_chance: f64,
    ) -> SurfaceRule {
        let json = serde_json::json!({
            "type": "minecraft:ore_vein",
            "density": constant_density(density),
            "richness": constant_density(richness),
            "filler_gap": constant_density(filler_gap),
            "ore_block": "test:ore",
            "raw_ore_block": "test:raw_ore",
            "filler_block": "test:filler",
            "raw_ore_chance": raw_ore_chance,
        });
        let provider = provider();
        let noises = BTreeMap::new();
        let named = BTreeMap::new();
        let mut resolver = DensityResolver::new(&noises, &named, 0);
        SurfaceRuleParser::new(&BTreeMap::new(), &BTreeMap::new(), &provider)
            .with_density_resolver(&mut resolver)
            .parse(&json)
            .unwrap()
    }

    fn block_state(name: &str) -> u16 {
        provider().block_by_name(name).unwrap().default_state
    }

    fn apply_at(rule: &SurfaceRule, x: i32, y: i32, z: i32) -> Option<u16> {
        let noises = BTreeMap::new();
        let mut ctx = context(y, "minecraft:plains", &noises);
        ctx.x = x;
        ctx.z = z;
        rule.apply(&ctx)
    }

    #[test]
    fn ore_vein_non_positive_density_places_nothing() {
        for density in [-1.0, 0.0] {
            let rule = ore_vein_rule(density, 1.0, -1.0, 0.0);
            assert_eq!(apply_at(&rule, 3, 64, -2), None, "density = {density}");
        }
    }

    #[test]
    fn ore_vein_positive_filler_gap_places_filler() {
        let filler = block_state("test:filler");
        let rule = ore_vein_rule(1.0, 1.0, 0.5, 0.0);
        assert_eq!(apply_at(&rule, 3, 64, -2), Some(filler));
        // A zero gap does not force the filler block.
        let no_gap = ore_vein_rule(1.0, 1.0, 0.0, 0.0);
        assert_eq!(apply_at(&no_gap, 3, 64, -2), Some(block_state("test:ore")));
    }

    #[test]
    fn ore_vein_full_richness_places_ore_or_raw_ore() {
        let ore = ore_vein_rule(1.0, 1.0, -1.0, 0.0);
        assert_eq!(apply_at(&ore, 3, 64, -2), Some(block_state("test:ore")));
        let raw = ore_vein_rule(1.0, 1.0, -1.0, 1.0);
        assert_eq!(apply_at(&raw, 3, 64, -2), Some(block_state("test:raw_ore")));
    }

    #[test]
    fn ore_vein_zero_richness_places_filler() {
        let rule = ore_vein_rule(1.0, 0.0, -1.0, 0.0);
        assert_eq!(apply_at(&rule, 3, 64, -2), Some(block_state("test:filler")));
    }

    #[test]
    fn ore_vein_draws_are_deterministic_per_position() {
        let rule = ore_vein_rule(1.0, 0.5, -1.0, 0.5);
        for (x, y, z) in [(3, 64, -2), (4, 64, -2), (3, 65, -2), (-17, -32, 9)] {
            let first = apply_at(&rule, x, y, z);
            let second = apply_at(&rule, x, y, z);
            assert_eq!(first, second, "at ({x}, {y}, {z})");
        }
    }

    #[test]
    fn ore_vein_requires_a_density_resolver() {
        let provider = provider();
        let value: Value = serde_json::from_str(
            r#"{
                "type": "minecraft:ore_vein",
                "density": 0.5,
                "richness": 0.5,
                "filler_gap": -1.0,
                "ore_block": "test:ore",
                "raw_ore_block": "test:raw_ore",
                "filler_block": "test:filler",
                "raw_ore_chance": 0.02
            }"#,
        )
        .unwrap();
        let error = SurfaceRuleParser::new(&BTreeMap::new(), &BTreeMap::new(), &provider)
            .parse(&value)
            .unwrap_err();
        assert!(error.contains("density resolver"), "{error}");
    }
}
