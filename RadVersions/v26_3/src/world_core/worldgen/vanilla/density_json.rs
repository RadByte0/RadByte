//! Resolves vanilla `density_function` JSON from the 26.3 datapack into
//! [`DensityFunction`] AST nodes.
//!
//! Named density functions are memoized as shared [`Arc`] subtrees (plan
//! 5.1), noise references are seeded through
//! [`Xoroshiro128PlusPlus::fork_with_name`], and unsupported nodes fail loudly
//! with the offending type so the dataset can be re-checked.
//!
//! Resolution is budgeted so a malicious datapack cannot force exponential
//! tree expansion or unbounded recursion: diamond references to named
//! functions resolve to a cheap [`DensityFunction::Shared`] pointer instead
//! of a cloned subtree, every node instance actually created (plus every
//! subtree node cloned by `lerp`/`interval_select`) is charged against
//! `MAX_RESOLVED_NODES`, and nested resolution deeper than
//! `MAX_RESOLUTION_DEPTH` is rejected.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use rustc_hash::FxHashMap;
use serde_json::Value;

use super::datapack::NoiseDef;
use super::density::{DensityFunction, EndIslandNoise, SplineTree, SplineValue};
use super::noise::{BlendedNoise, NormalNoise};
use super::random::Xoroshiro128PlusPlus;

/// Maximum number of density-function node instances one resolver may
/// create over its lifetime (plan 5.1).
///
/// Counts every node built from JSON, every synthetic node built by the
/// `lerp`/`interval_select` rewrites, every node cloned by those rewrites
/// (a [`DensityFunction::Shared`] clone counts once: it is a pointer bump),
/// and one per named-reference wrapper. Vanilla datapacks resolve in the
/// low thousands; the cap sits far above that while still bounding the
/// work a hostile datapack can force into a single generator build.
const MAX_RESOLVED_NODES: usize = 100_000;

/// Maximum nesting depth of density-function resolution (plan 5.1).
///
/// Counts named-reference expansion and anonymous JSON nesting alike, so
/// the resolved tree's `compute` recursion depth stays in the hundreds of
/// frames for datapack-resolved graphs (hand-built trees are unaffected).
const MAX_RESOLUTION_DEPTH: usize = 256;

/// Stack reserved for the scoped thread top-level resolution runs on.
///
/// Resolution recursion frames are large (the typed-node dispatch is one
/// big match), so at the depth budget a hostile datapack can request
/// several MiB of stack in debug builds. Running the outermost resolve on
/// a thread with this much stack keeps the depth guard, not the caller's
/// stack size, as the binding limit; nested resolves reuse that thread.
/// Spawn is attempted per top-level resolve (generator construction only)
/// and falls back to running inline if the platform refuses the thread.
const RESOLVER_STACK_BYTES: usize = 32 * 1024 * 1024;

/// Resolves density-function JSON using the datapack's noise and density registries.
pub struct DensityResolver<'a> {
    noises: &'a BTreeMap<String, NoiseDef>,
    named: &'a BTreeMap<String, Value>,
    factory: Xoroshiro128PlusPlus,
    /// Memoized named functions, stored once and shared via
    /// [`DensityFunction::Shared`] at every reference site.
    resolved: HashMap<String, Arc<DensityFunction>>,
    resolving: Vec<String>,
    /// Current [`DensityResolver::resolve`] nesting depth.
    depth: usize,
    /// Node instances charged so far; see [`MAX_RESOLVED_NODES`].
    nodes_created: usize,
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
            depth: 0,
            nodes_created: 0,
        }
    }

    /// Resolves a JSON density-function node.
    ///
    /// Nested resolution deeper than `MAX_RESOLUTION_DEPTH` fails instead
    /// of recursing unboundedly, and creating more than
    /// `MAX_RESOLVED_NODES` node instances over the resolver's lifetime
    /// fails instead of expanding a hostile datapack without bound. A
    /// failed resolve charges nothing, so sibling fields resolved through
    /// the same resolver (via `.ok()` fallbacks) are unaffected.
    pub fn resolve(&mut self, json: &Value) -> Result<DensityFunction, String> {
        if self.depth > 0 {
            return self.resolve_counted(json);
        }
        // Outermost resolve: run on a large-stack scoped thread so the
        // depth budget binds before the caller's stack does (see
        // `RESOLVER_STACK_BYTES`). Nested resolves come back through this
        // function with `depth > 0` and run directly on that thread.
        let spawned = std::thread::scope(|scope| {
            let handle = std::thread::Builder::new()
                .stack_size(RESOLVER_STACK_BYTES)
                .spawn_scoped(scope, || self.resolve_counted(json));
            match handle {
                Ok(handle) => Some(handle.join()),
                Err(_) => None,
            }
        });
        match spawned {
            Some(Ok(result)) => result,
            Some(Err(_)) => Err("density function resolution panicked".to_string()),
            // Thread spawn refused (e.g. unsupported platform): run inline.
            None => self.resolve_counted(json),
        }
    }

    fn resolve_counted(&mut self, json: &Value) -> Result<DensityFunction, String> {
        self.depth += 1;
        if self.depth > MAX_RESOLUTION_DEPTH {
            self.depth -= 1;
            return Err(format!(
                "density function resolution exceeds max depth {MAX_RESOLUTION_DEPTH}"
            ));
        }
        let charged_before = self.nodes_created;
        let result = self.resolve_inner(json);
        self.depth -= 1;
        if result.is_err() {
            self.nodes_created = charged_before;
        }
        result
    }

    fn resolve_inner(&mut self, json: &Value) -> Result<DensityFunction, String> {
        match json {
            Value::Number(n) => {
                self.charge(1)?;
                Ok(DensityFunction::Constant(n.as_f64().unwrap_or(0.0)))
            }
            Value::String(reference) => self.resolve_named(reference),
            Value::Object(map) => {
                let kind = map
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "density function object without 'type'".to_string())?;
                self.charge(1)?;
                self.resolve_typed(kind, map)
            }
            other => Err(format!("unsupported density function JSON: {other}")),
        }
    }

    /// Charges `nodes` newly created node instances against
    /// [`MAX_RESOLVED_NODES`].
    fn charge(&mut self, nodes: usize) -> Result<(), String> {
        self.nodes_created = self.nodes_created.saturating_add(nodes);
        if self.nodes_created > MAX_RESOLVED_NODES {
            return Err(format!(
                "density function resolution exceeds max resolved nodes {MAX_RESOLVED_NODES}"
            ));
        }
        Ok(())
    }

    /// Charges the nodes a clone of `root` would create.
    ///
    /// [`DensityFunction::Shared`] subtrees count once (cloning them is an
    /// `Arc` bump, which is exactly why named diamonds stay linear); every
    /// other node in the subtree is a fresh instance after cloning. The
    /// walk stops as soon as the budget is exceeded.
    fn charge_subtree(&mut self, root: &DensityFunction) -> Result<(), String> {
        enum Ref<'a> {
            Function(&'a DensityFunction),
            Spline(&'a SplineTree),
        }
        let mut count = 0_usize;
        let mut stack = vec![Ref::Function(root)];
        while let Some(reference) = stack.pop() {
            count += 1;
            if self.nodes_created.saturating_add(count) > MAX_RESOLVED_NODES {
                return Err(format!(
                    "density function resolution exceeds max resolved nodes {MAX_RESOLVED_NODES}"
                ));
            }
            match reference {
                Ref::Function(node) => match node {
                    DensityFunction::Constant(_)
                    | DensityFunction::Noise(_, _, _)
                    | DensityFunction::ShiftA(_)
                    | DensityFunction::ShiftB(_)
                    | DensityFunction::Blended(_)
                    | DensityFunction::YClampedGradient { .. }
                    | DensityFunction::DistanceToPoint { .. }
                    | DensityFunction::EndOuterIslands(_)
                    | DensityFunction::Shared(_) => {}
                    DensityFunction::ShiftedNoise {
                        shift_x,
                        shift_y,
                        shift_z,
                        ..
                    } => stack.extend([
                        Ref::Function(shift_x),
                        Ref::Function(shift_y),
                        Ref::Function(shift_z),
                    ]),
                    DensityFunction::Spline(input, _) => stack.push(Ref::Function(input)),
                    DensityFunction::RangeChoice {
                        input,
                        when_in_range,
                        when_out_of_range,
                        ..
                    } => stack.extend([
                        Ref::Function(input),
                        Ref::Function(when_in_range),
                        Ref::Function(when_out_of_range),
                    ]),
                    DensityFunction::Add(a, b)
                    | DensityFunction::Sub(a, b)
                    | DensityFunction::Mul(a, b)
                    | DensityFunction::Div(a, b)
                    | DensityFunction::Min(a, b)
                    | DensityFunction::Max(a, b) => {
                        stack.push(Ref::Function(a));
                        stack.push(Ref::Function(b));
                    }
                    DensityFunction::Negate(a)
                    | DensityFunction::Abs(a)
                    | DensityFunction::Square(a)
                    | DensityFunction::Cube(a)
                    | DensityFunction::HalfNegative(a)
                    | DensityFunction::QuarterNegative(a)
                    | DensityFunction::Squeeze(a)
                    | DensityFunction::Interpolated(a) => stack.push(Ref::Function(a)),
                    DensityFunction::Clamp(a, _, _) => stack.push(Ref::Function(a)),
                    DensityFunction::FlatCache { inner, .. }
                    | DensityFunction::Cache2D { inner, .. }
                    | DensityFunction::CacheOnce { inner, .. } => {
                        stack.push(Ref::Function(inner));
                    }
                    DensityFunction::SplineTree(tree) => stack.push(Ref::Spline(tree)),
                    DensityFunction::FindTopSurface {
                        input,
                        lower_bound,
                        upper_bound,
                        ..
                    } => stack.extend([
                        Ref::Function(input),
                        Ref::Function(lower_bound),
                        Ref::Function(upper_bound),
                    ]),
                    DensityFunction::SliceY { input, .. } => {
                        stack.push(Ref::Function(input));
                    }
                },
                Ref::Spline(tree) => {
                    stack.push(Ref::Function(&tree.coordinate));
                    for (_, value, _) in &tree.points {
                        match value {
                            SplineValue::Constant(_) => {}
                            SplineValue::Spline(nested) => {
                                stack.push(Ref::Spline(nested));
                            }
                            SplineValue::Function(function) => {
                                stack.push(Ref::Function(function));
                            }
                        }
                    }
                }
            }
        }
        self.charge(count)
    }

    fn resolve_named(&mut self, reference: &str) -> Result<DensityFunction, String> {
        let name = if reference.contains(':') {
            reference.to_owned()
        } else {
            format!("minecraft:{reference}")
        };
        if let Some(shared) = self.resolved.get(&name) {
            let shared = Arc::clone(shared);
            self.charge(1)?;
            return Ok(DensityFunction::Shared(shared));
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
        self.charge(1)?;
        let shared = Arc::new(resolved);
        self.resolved.insert(name, Arc::clone(&shared));
        Ok(DensityFunction::Shared(shared))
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
                // The rewrite nests one RangeChoice per threshold, so the
                // thresholds themselves consume resolution depth (plan 5.1).
                if self.depth + thresholds.len() > MAX_RESOLUTION_DEPTH {
                    return Err(format!(
                        "density function resolution exceeds max depth {MAX_RESOLUTION_DEPTH}"
                    ));
                }
                self.charge(thresholds.len())?;
                let mut function_nodes = Vec::with_capacity(functions.len());
                for function in functions {
                    function_nodes.push(self.resolve(function)?);
                }
                let mut result = function_nodes
                    .pop()
                    .unwrap_or(DensityFunction::Constant(0.0));
                for threshold in thresholds.iter().rev() {
                    // Each level clones `input`; charge the cloned nodes
                    // (a Shared input is one node: an Arc bump).
                    self.charge_subtree(&input)?;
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
                // The rewrite below clones `first` and builds Add/Mul/Sub;
                // charge both (a Shared `first` clones as one Arc bump).
                self.charge_subtree(&first)?;
                self.charge(3)?;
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
            "minecraft:end_outer_islands" => {
                DensityFunction::EndOuterIslands(Arc::new(EndIslandNoise::vanilla()))
            }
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
        // Nested splines recurse without passing through `resolve`, so
        // they take their own depth slot (and count as one created node).
        self.depth += 1;
        if self.depth > MAX_RESOLUTION_DEPTH {
            self.depth -= 1;
            return Err(format!(
                "density function resolution exceeds max depth {MAX_RESOLUTION_DEPTH}"
            ));
        }
        let charged_before = self.nodes_created;
        let result = self.parse_spline_inner(json);
        self.depth -= 1;
        match result {
            Ok(tree) => {
                self.charge(1)?;
                Ok(tree)
            }
            Err(error) => {
                self.nodes_created = charged_before;
                Err(error)
            }
        }
    }

    fn parse_spline_inner(&mut self, json: &Value) -> Result<SplineTree, String> {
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn resolver<'a>(
        noises: &'a BTreeMap<String, NoiseDef>,
        named: &'a BTreeMap<String, Value>,
    ) -> DensityResolver<'a> {
        DensityResolver::new(noises, named, 42)
    }

    /// `f0 = 3`, `fi = add(f{i-1}, f{i-1})`: resolving `f20` without
    /// sharing would build a ~2M-node tree; with memoized `Arc` roots it
    /// stays linear and both children of every `add` are the same `Arc`.
    #[test]
    fn diamond_named_references_resolve_linearly_and_share_subtrees() {
        let mut named = BTreeMap::new();
        named.insert("minecraft:f0".to_owned(), json!(3.0));
        for i in 1..=20 {
            named.insert(
                format!("minecraft:f{i}"),
                json!({
                    "type": "minecraft:add",
                    "left": format!("minecraft:f{}", i - 1),
                    "right": format!("minecraft:f{}", i - 1),
                }),
            );
        }
        let noises = BTreeMap::new();
        let mut resolver = resolver(&noises, &named);
        let resolved = resolver
            .resolve(&json!("minecraft:f20"))
            .expect("diamond resolves within budget");
        assert_eq!(resolved.compute(0, 0, 0), 3.0 * 2f64.powi(20));
        assert_eq!(resolver.resolved.len(), 21);
        assert!(
            resolver.nodes_created <= 200,
            "diamond charged {} nodes, expected linear in the 21 named functions",
            resolver.nodes_created
        );
        let DensityFunction::Shared(root) = &resolved else {
            panic!("named reference must resolve to a Shared root, got {resolved:?}");
        };
        let DensityFunction::Add(left, right) = &**root else {
            panic!("f20 body must be an add, got {root:?}");
        };
        let (DensityFunction::Shared(left), DensityFunction::Shared(right)) = (&**left, &**right)
        else {
            panic!("add children must be Shared references");
        };
        assert!(
            Arc::ptr_eq(left, right),
            "both diamond children must share the one memoized subtree"
        );
    }

    /// `lerp` clones `first` and `interval_select` clones `input` per
    /// threshold; with named (Shared) inputs those clones are pointer
    /// bumps and the results match the pre-sharing arithmetic.
    #[test]
    fn lerp_and_interval_select_clone_shared_inputs_cheaply() {
        let mut named = BTreeMap::new();
        named.insert("minecraft:base".to_owned(), json!(2.0));
        named.insert("minecraft:inp".to_owned(), json!(5.0));
        let noises = BTreeMap::new();
        let mut resolver = resolver(&noises, &named);

        let lerped = resolver
            .resolve(&json!({
                "type": "minecraft:lerp",
                "alpha": 0.25,
                "first": "minecraft:base",
                "second": 10.0,
            }))
            .expect("lerp resolves");
        assert_eq!(lerped.compute(0, 0, 0), 4.0);

        let selected = resolver
            .resolve(&json!({
                "type": "minecraft:interval_select",
                "input": "minecraft:inp",
                "thresholds": [0.0, 10.0],
                "functions": [100.0, 200.0, 300.0],
            }))
            .expect("interval_select resolves");
        assert_eq!(selected.compute(0, 0, 0), 200.0);
        assert!(
            resolver.nodes_created < 100,
            "shared lerp/interval_select charged {} nodes",
            resolver.nodes_created
        );
    }

    /// A wide anonymous graph past [`MAX_RESOLVED_NODES`] distinct node
    /// instances is rejected instead of being built.
    #[test]
    fn over_budget_graph_is_rejected() {
        // Balanced add tree: 60_000 leaves => 119_999 node instances.
        let mut level: Vec<Value> = (0..60_000).map(|i| json!(f64::from(i))).collect();
        while level.len() > 1 {
            let mut next = Vec::with_capacity(level.len() / 2 + 1);
            let mut iter = level.into_iter();
            while let Some(left) = iter.next() {
                match iter.next() {
                    Some(right) => next.push(json!({
                        "type": "minecraft:add",
                        "left": left,
                        "right": right,
                    })),
                    None => next.push(left),
                }
            }
            level = next;
        }
        let root = level.pop().expect("one root");
        let noises = BTreeMap::new();
        let named = BTreeMap::new();
        let mut resolver = resolver(&noises, &named);
        let error = resolver
            .resolve(&root)
            .expect_err("over-budget graph must not resolve");
        assert!(
            error.contains("max resolved nodes"),
            "unexpected error: {error}"
        );
    }

    /// A named-reference chain deeper than [`MAX_RESOLUTION_DEPTH`] fails
    /// with an error instead of overflowing the stack, and the failed
    /// attempt does not poison the resolver for memoized siblings.
    #[test]
    fn deep_named_chain_is_rejected_without_stack_overflow() {
        let mut named = BTreeMap::new();
        named.insert("minecraft:f0".to_owned(), json!(1.0));
        for i in 1..=300 {
            named.insert(
                format!("minecraft:f{i}"),
                json!({
                    "type": "minecraft:negate",
                    "input": format!("minecraft:f{}", i - 1),
                }),
            );
        }
        let noises = BTreeMap::new();
        let mut resolver = resolver(&noises, &named);

        let shallow = resolver
            .resolve(&json!("minecraft:f100"))
            .expect("100-deep chain resolves within budget");
        assert_eq!(shallow.compute(0, 0, 0), 1.0);

        let error = resolver
            .resolve(&json!("minecraft:f300"))
            .expect_err("300-deep chain must exceed the depth budget");
        assert!(error.contains("max depth"), "unexpected error: {error}");

        let again = resolver
            .resolve(&json!("minecraft:f100"))
            .expect("memoized sibling still resolves after a failed attempt");
        assert_eq!(again.compute(0, 0, 0), 1.0);
    }

    // --- Plan 11.1 deterministic fuzz regression (hand-rolled, no deps) ---
    struct FuzzRng(u64);
    impl FuzzRng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            if n == 0 {
                0
            } else {
                (self.next_u64() % n as u64) as usize
            }
        }
    }

    #[test]
    fn fuzz_regression_resolve_mutated_json_no_panic() {
        // Fresh resolver per iteration: `resolve` charges a lifetime node
        // budget, so reuse would silently degrade later cases to budget
        // errors instead of exercising resolution.
        let mut named = BTreeMap::new();
        named.insert("minecraft:base".to_owned(), json!(2.0));
        named.insert(
            "minecraft:derived".to_owned(),
            json!({
                "type": "minecraft:add",
                "left": "minecraft:base",
                "right": 1.5,
            }),
        );
        let noises = BTreeMap::new();
        let valid = br#"{"type":"minecraft:add","left":{"type":"minecraft:mul","left":"minecraft:derived","right":3.0},"right":{"type":"minecraft:spline","spline":{"coordinate":0.0,"points":[{"location":0.0,"value":1.0},{"location":10.0,"value":2.0}]}}}"#;
        // JSON-ish alphabet keeps many mutations parseable, so resolution
        // (not just the JSON parser) is exercised.
        const ALPHABET: &[u8] = b"{}[]\",:0123456789.truefalsn.typeaddminecraft:-";
        let mut rng = FuzzRng(0xDE57_7101);
        for _ in 0..600 {
            let mut data = valid.to_vec();
            for _ in 0..1 + rng.below(5) {
                let pos = rng.below(data.len());
                data[pos] = ALPHABET[rng.below(ALPHABET.len())];
            }
            if rng.below(4) == 0 {
                data.truncate(rng.below(data.len() + 1));
            }
            if let Ok(value) = serde_json::from_slice::<Value>(&data) {
                let mut resolver = resolver(&noises, &named);
                let _ = resolver.resolve(&value);
            }
        }
    }

    #[test]
    fn rejects_malformed_density_shapes_without_panic() {
        // Plan 11.2 security sweep: unsupported shapes/types reject with
        // Err (the resolver already converts a caught panic to Err too).
        let noises = BTreeMap::new();
        let named = BTreeMap::new();
        for value in [
            json!(null),
            json!(true),
            json!([1, 2, 3]),
            json!({"no_type": 1}),
            json!({"type": 123}),
            json!({"type": "minecraft:nonexistent_xyz"}),
            json!("minecraft:missing_xyz"),
            json!({"type": "minecraft:add", "left": 1.0}), // missing right
            json!({"type": "minecraft:constant", "argument": "nope"}),
        ] {
            let mut resolver = resolver(&noises, &named);
            assert!(resolver.resolve(&value).is_err(), "must reject: {value}");
        }
    }
}
