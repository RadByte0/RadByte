//! Resolves vanilla `density_function` JSON from the 26.3 datapack into
//! [`DensityFunction`] AST nodes.
//!
//! Named density functions are memoized, noise references are seeded through
//! [`Xoroshiro128PlusPlus::fork_with_name`], and unsupported nodes fail loudly
//! with the offending type so the dataset can be re-checked.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use rustc_hash::FxHashMap;
use serde_json::Value;

use super::datapack::NoiseDef;
use super::density::{DensityFunction, SplineTree, SplineValue};
use super::noise::{BlendedNoise, NormalNoise};
use super::random::Xoroshiro128PlusPlus;

/// Resolves density-function JSON using the datapack's noise and density registries.
pub struct DensityResolver<'a> {
    noises: &'a BTreeMap<String, NoiseDef>,
    named: &'a BTreeMap<String, Value>,
    factory: Xoroshiro128PlusPlus,
    resolved: HashMap<String, DensityFunction>,
    resolving: Vec<String>,
}

impl<'a> DensityResolver<'a> {
    /// Creates a resolver for `seed` over the datapack registries.
    #[must_use]
    pub fn new(
        noises: &'a BTreeMap<String, NoiseDef>,
        named: &'a BTreeMap<String, Value>,
        seed: i64,
    ) -> Self {
        let mut base = Xoroshiro128PlusPlus::from_seed(seed);
        let factory = base.fork_positional_factory();
        Self {
            noises,
            named,
            factory,
            resolved: HashMap::new(),
            resolving: Vec::new(),
        }
    }

    /// Resolves a JSON density-function node.
    pub fn resolve(&mut self, json: &Value) -> Result<DensityFunction, String> {
        match json {
            Value::Number(n) => Ok(DensityFunction::Constant(n.as_f64().unwrap_or(0.0))),
            Value::String(reference) => self.resolve_named(reference),
            Value::Object(map) => {
                let kind = map
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "density function object without 'type'".to_string())?;
                self.resolve_typed(kind, map)
            }
            other => Err(format!("unsupported density function JSON: {other}")),
        }
    }

    fn resolve_named(&mut self, reference: &str) -> Result<DensityFunction, String> {
        let name = if reference.contains(':') {
            reference.to_owned()
        } else {
            format!("minecraft:{reference}")
        };
        if let Some(resolved) = self.resolved.get(&name) {
            return Ok(resolved.clone());
        }
        if self.resolving.iter().any(|entry| entry == &name) {
            return Err(format!("cyclic density function reference '{name}'"));
        }
        let json = self
            .named
            .get(&name)
            .ok_or_else(|| format!("unknown density function '{name}'"))?
            .clone();
        self.resolving.push(name.clone());
        let resolved = self.resolve(&json);
        self.resolving.pop();
        let resolved = resolved?;
        self.resolved.insert(name, resolved.clone());
        Ok(resolved)
    }

    fn noise_for(&self, name: &str) -> Result<NormalNoise, String> {
        let def = self
            .noises
            .get(name)
            .ok_or_else(|| format!("unknown noise '{name}'"))?;
        let mut rng = self.factory.fork_with_name(name);
        Ok(NormalNoise::new(
            &mut rng,
            def.first_octave(),
            &def.amplitudes(),
        ))
    }

    fn resolve_typed(
        &mut self,
        kind: &str,
        map: &serde_json::Map<String, Value>,
    ) -> Result<DensityFunction, String> {
        let field = |key: &str| -> Result<&Value, String> {
            map.get(key)
                .ok_or_else(|| format!("'{kind}' is missing '{key}'"))
        };
        let number = |key: &str| -> Result<f64, String> {
            field(key)?
                .as_f64()
                .ok_or_else(|| format!("'{kind}.{key}' must be a number"))
        };
        let child = |this: &mut Self, key: &str| -> Result<DensityFunction, String> {
            let value = map
                .get(key)
                .ok_or_else(|| format!("'{kind}' is missing '{key}'"))?
                .clone();
            this.resolve(&value)
        };
        Ok(match kind {
            "minecraft:constant" => DensityFunction::Constant(number("argument")?),
            "minecraft:y_clamped_gradient" => DensityFunction::YClampedGradient {
                from_y: number("from_y")? as i32,
                to_y: number("to_y")? as i32,
                from_value: number("from_value")?,
                to_value: number("to_value")?,
            },
            "minecraft:gradient" => {
                let axis = field("axis")?
                    .as_str()
                    .ok_or("'minecraft:gradient.axis' must be a string")?;
                if axis != "y" {
                    return Err(format!("gradient axis '{axis}' is not supported"));
                }
                DensityFunction::YClampedGradient {
                    from_y: number("from_coordinate")? as i32,
                    to_y: number("to_coordinate")? as i32,
                    from_value: number("from_value")?,
                    to_value: number("to_value")?,
                }
            }
            "minecraft:add" => DensityFunction::Add(
                Box::new(child(self, "left")?),
                Box::new(child(self, "right")?),
            ),
            "minecraft:sub" => DensityFunction::Sub(
                Box::new(child(self, "left")?),
                Box::new(child(self, "right")?),
            ),
            "minecraft:mul" => DensityFunction::Mul(
                Box::new(child(self, "left")?),
                Box::new(child(self, "right")?),
            ),
            "minecraft:div" => DensityFunction::Div(
                Box::new(child(self, "left")?),
                Box::new(child(self, "right")?),
            ),
            "minecraft:negate" => DensityFunction::Negate(Box::new(child(self, "input")?)),
            "minecraft:min" => DensityFunction::Min(
                Box::new(child(self, "left")?),
                Box::new(child(self, "right")?),
            ),
            "minecraft:max" => DensityFunction::Max(
                Box::new(child(self, "left")?),
                Box::new(child(self, "right")?),
            ),
            "minecraft:abs" => DensityFunction::Abs(Box::new(child(self, "input")?)),
            "minecraft:square" => DensityFunction::Square(Box::new(child(self, "input")?)),
            "minecraft:cube" => DensityFunction::Cube(Box::new(child(self, "input")?)),
            "minecraft:half_negative" => {
                DensityFunction::HalfNegative(Box::new(child(self, "input")?))
            }
            "minecraft:quarter_negative" => {
                DensityFunction::QuarterNegative(Box::new(child(self, "input")?))
            }
            "minecraft:squeeze" => DensityFunction::Squeeze(Box::new(child(self, "input")?)),
            "minecraft:clamp" => DensityFunction::Clamp(
                Box::new(child(self, "input")?),
                number("min")?,
                number("max")?,
            ),
            "minecraft:range_choice" => DensityFunction::RangeChoice {
                input: Box::new(child(self, "input")?),
                min_inclusive: number("min_inclusive")?,
                max_exclusive: number("max_exclusive")?,
                when_in_range: Box::new(child(self, "when_in_range")?),
                when_out_of_range: Box::new(child(self, "when_out_of_range")?),
            },
            "minecraft:interval_select" => {
                let input = child(self, "input")?;
                let thresholds = field("thresholds")?
                    .as_array()
                    .ok_or("'minecraft:interval_select.thresholds' must be an array")?
                    .iter()
                    .map(|t| t.as_f64().ok_or("threshold must be a number"))
                    .collect::<Result<Vec<_>, _>>()?;
                let functions = field("functions")?
                    .as_array()
                    .ok_or("'minecraft:interval_select.functions' must be an array")?;
                if functions.len() != thresholds.len() + 1 {
                    return Err(format!(
                        "interval_select has {} functions for {} thresholds",
                        functions.len(),
                        thresholds.len()
                    ));
                }
                let mut function_nodes = Vec::with_capacity(functions.len());
                for function in functions {
                    function_nodes.push(self.resolve(function)?);
                }
                let mut result = function_nodes
                    .pop()
                    .unwrap_or(DensityFunction::Constant(0.0));
                for threshold in thresholds.iter().rev() {
                    let fallback = function_nodes
                        .pop()
                        .unwrap_or(DensityFunction::Constant(0.0));
                    result = DensityFunction::RangeChoice {
                        input: Box::new(input.clone()),
                        min_inclusive: *threshold,
                        max_exclusive: f64::INFINITY,
                        when_in_range: Box::new(result),
                        when_out_of_range: Box::new(fallback),
                    };
                }
                result
            }
            "minecraft:lerp" => {
                let alpha = child(self, "alpha")?;
                let first = child(self, "first")?;
                let second = child(self, "second")?;
                // first + alpha * (second - first)
                DensityFunction::Add(
                    Box::new(first.clone()),
                    Box::new(DensityFunction::Mul(
                        Box::new(alpha),
                        Box::new(DensityFunction::Sub(Box::new(second), Box::new(first))),
                    )),
                )
            }
            "minecraft:noise" => {
                let noise = self.noise_for(
                    field("noise")?
                        .as_str()
                        .ok_or("'minecraft:noise.noise' must be a string")?,
                )?;
                let xz_scale = number("xz_scale")?;
                let y_scale = number("y_scale")?;
                if map.contains_key("shift_x") || map.contains_key("shift_z") {
                    // 26.3 attaches the terrain warp to plain `noise` nodes.
                    let shift_x = child(self, "shift_x")?;
                    let shift_y = if map.contains_key("shift_y") {
                        child(self, "shift_y")?
                    } else {
                        DensityFunction::Constant(0.0)
                    };
                    let shift_z = child(self, "shift_z")?;
                    DensityFunction::ShiftedNoise {
                        noise,
                        xz_scale,
                        y_scale,
                        shift_x: Box::new(shift_x),
                        shift_y: Box::new(shift_y),
                        shift_z: Box::new(shift_z),
                    }
                } else {
                    DensityFunction::Noise(noise, xz_scale, y_scale)
                }
            }
            "minecraft:shifted_noise" => DensityFunction::ShiftedNoise {
                noise: self.noise_for(
                    field("noise")?
                        .as_str()
                        .ok_or("'minecraft:shifted_noise.noise' must be a string")?,
                )?,
                xz_scale: number("xz_scale")?,
                y_scale: number("y_scale")?,
                shift_x: Box::new(child(self, "shift_x")?),
                shift_y: Box::new(child(self, "shift_y")?),
                shift_z: Box::new(child(self, "shift_z")?),
            },
            "minecraft:shift_a" => DensityFunction::ShiftA(
                self.noise_for(
                    field("noise")?
                        .as_str()
                        .ok_or("'shift_a.noise' must be a string")?,
                )?,
            ),
            "minecraft:shift_b" => DensityFunction::ShiftB(
                self.noise_for(
                    field("noise")?
                        .as_str()
                        .ok_or("'shift_b.noise' must be a string")?,
                )?,
            ),
            "minecraft:old_blended_noise" => {
                let mut rng = self.factory.fork_with_name("minecraft:terrain");
                DensityFunction::Blended(BlendedNoise::with_parameters(
                    &mut rng,
                    number("xz_scale")?,
                    number("y_scale")?,
                    number("xz_factor")?,
                    number("y_factor")?,
                    number("smear_scale_multiplier")?,
                ))
            }
            "minecraft:interpolated" => {
                // Cell sizes are validated but interpolation is done by NoiseChunk (4x8).
                let _ = (number("cell_size_xz")?, number("cell_size_y")?);
                DensityFunction::Interpolated(Box::new(child(self, "input")?))
            }
            "minecraft:cache" | "minecraft:cache_once" => DensityFunction::CacheOnce {
                inner: Box::new(child(self, "input")?),
                cache: Arc::new(RwLock::new(None)),
            },
            "minecraft:flat_cache" => DensityFunction::FlatCache {
                inner: Box::new(child(self, "input")?),
                cache: Arc::new(RwLock::new(FxHashMap::default())),
            },
            "minecraft:cache_2d" => DensityFunction::Cache2D {
                inner: Box::new(child(self, "input")?),
                cache: Arc::new(RwLock::new(FxHashMap::default())),
            },
            "minecraft:blend_density" => child(self, "input")?,
            "minecraft:slice" => {
                let axis = field("axis")?
                    .as_str()
                    .ok_or("'minecraft:slice.axis' must be a string")?;
                if axis != "y" {
                    return Err(format!("slice axis '{axis}' is not supported"));
                }
                DensityFunction::SliceY {
                    coordinate: number("coordinate")? as i32,
                    input: Box::new(child(self, "input")?),
                }
            }
            "minecraft:distance_to_point" => {
                let metric = field("metric")?
                    .as_str()
                    .ok_or("'minecraft:distance_to_point.metric' must be a string")?;
                if metric != "euclidean" {
                    return Err(format!(
                        "distance_to_point metric '{metric}' is not supported"
                    ));
                }
                let point = field("point")?
                    .as_array()
                    .ok_or("'minecraft:distance_to_point.point' must be an array")?;
                if point.len() != 3 {
                    return Err(
                        "'minecraft:distance_to_point.point' must have 3 entries".to_string()
                    );
                }
                let coord = |v: &Value| {
                    v.as_f64().ok_or_else(|| {
                        "distance_to_point point entries must be numbers".to_string()
                    })
                };
                DensityFunction::DistanceToPoint {
                    point: [coord(&point[0])?, coord(&point[1])?, coord(&point[2])?],
                }
            }
            "minecraft:end_outer_islands" => DensityFunction::EndOuterIslands,
            "minecraft:blend_alpha" => DensityFunction::Constant(1.0),
            "minecraft:blend_offset" => DensityFunction::Constant(0.0),
            // No structure density is modelled, so the beardifier contribution is zero.
            "minecraft:beardifier" => DensityFunction::Constant(0.0),
            "minecraft:spline" => {
                DensityFunction::SplineTree(Box::new(self.parse_spline(field("spline")?)?))
            }
            "minecraft:find_top_surface" => {
                // 26.3 names the child `density`; older packs used `input`.
                let density = map
                    .get("density")
                    .or_else(|| map.get("input"))
                    .cloned()
                    .ok_or_else(|| {
                        "'minecraft:find_top_surface' is missing 'density'".to_string()
                    })?;
                let input = self.resolve(&density)?;
                let lower = field("lower_bound")?.clone();
                let upper = field("upper_bound")?.clone();
                let lower_bound = self.resolve(&lower)?;
                let upper_bound = self.resolve(&upper)?;
                let cell_height = map
                    .get("cell_height")
                    .and_then(Value::as_f64)
                    .map_or(1, |v| v as i32)
                    .max(1);
                DensityFunction::FindTopSurface {
                    input: Box::new(input),
                    lower_bound: Box::new(lower_bound),
                    upper_bound: Box::new(upper_bound),
                    cell_height,
                }
            }
            other => return Err(format!("unsupported density function type '{other}'")),
        })
    }

    fn parse_spline(&mut self, json: &Value) -> Result<SplineTree, String> {
        let map = json
            .as_object()
            .ok_or_else(|| "spline must be an object".to_string())?;
        let coordinate = {
            let value = map
                .get("coordinate")
                .ok_or_else(|| "spline is missing 'coordinate'".to_string())?
                .clone();
            self.resolve(&value)?
        };
        let points_json = map
            .get("points")
            .and_then(Value::as_array)
            .ok_or_else(|| "spline is missing 'points'".to_string())?;
        let mut points = Vec::with_capacity(points_json.len());
        for point in points_json {
            let point_map = point
                .as_object()
                .ok_or_else(|| "spline point must be an object".to_string())?;
            let location = point_map
                .get("location")
                .and_then(Value::as_f64)
                .ok_or_else(|| "spline point is missing 'location'".to_string())?;
            let derivative = point_map
                .get("derivative")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let value_json = point_map
                .get("value")
                .ok_or_else(|| "spline point is missing 'value'".to_string())?;
            let value = if value_json.is_object() && value_json.get("coordinate").is_some() {
                SplineValue::Spline(Box::new(self.parse_spline(value_json)?))
            } else if let Some(constant) = value_json.as_f64() {
                SplineValue::Constant(constant)
            } else {
                SplineValue::Function(Box::new(self.resolve(value_json)?))
            };
            points.push((location, value, derivative));
        }
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        Ok(SplineTree {
            coordinate: Box::new(coordinate),
            points,
        })
    }
}
