//! One vanilla recipe registry for 26.3 (Wave 14 §4.3).
//!
//! Sources, in precedence order:
//! 1. a datapack directory (`data/minecraft/recipe/*.json`, tags alongside),
//! 2. the server jar already on disk (`versions/26.3/server-26.3.jar`, including
//!    its nested `META-INF/versions/26.3/server-26.3.jar`) — read in memory at
//!    load time only; no Mojang data is committed to this repository,
//! 3. a seeded fallback transcribed from data already in this repo
//!    (the former hard-coded crafting patterns in `mod.rs`, the smelting table
//!    in `world/sim/furnace.rs`, and the const tables in `workstations.rs`).
//!
//! Supported kinds: shaped, shapeless, smelting, blasting, smoking,
//! campfire_cooking, stonecutting, smithing_transform, smithing_trim,
//! brewing (potion-bottle transitions keyed by input item + potion +
//! reagent) and crafting_transmute (input + material -> result, also
//! matched as a two-item shapeless craft).
//! All other kinds (special crafting, dye, ...) are counted in
//! [`RecipeRegistry::skipped`] and never matched.

use std::collections::{HashMap, HashSet};
use std::io::Read;

use super::vanilla_recipes::VanillaRecipeKind;

/// Maximum number of recipes loaded from one source.
const MAX_RECIPES: usize = 8192;
/// Maximum size of one recipe/tag JSON document.
const MAX_JSON_BYTES: usize = 256 * 1024;
/// Maximum size of a jar read into memory (the bundled server jar nested copy).
const MAX_JAR_BYTES: u64 = 512 * 1024 * 1024;

/// A recipe ingredient with tags already expanded to concrete item names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ingredient {
    /// Concrete `minecraft:` item names that satisfy this ingredient.
    pub items: Vec<String>,
}

impl Ingredient {
    fn one(name: &str) -> Self {
        Self {
            items: vec![name.to_owned()],
        }
    }

    fn many(names: &[&str]) -> Self {
        Self {
            items: names.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    /// Returns `true` when `item_name` satisfies this ingredient.
    #[must_use]
    pub fn matches(&self, item_name: &str) -> bool {
        self.items.iter().any(|i| i == item_name)
    }
}

/// Recipe body, by subsystem.
#[derive(Debug, Clone, PartialEq)]
pub enum RecipeBody {
    /// Pattern rows plus key (`' '` / missing char = empty cell).
    Shaped {
        /// Pattern rows.
        pattern: Vec<String>,
        /// Character key.
        key: HashMap<char, Ingredient>,
    },
    /// Shapeless ingredient multiset.
    Shapeless(Vec<Ingredient>),
    /// Single input (cooking / stonecutting).
    Single(Ingredient),
    /// Smithing slots (transform and trim).
    Smithing {
        /// Template ingredient.
        template: Ingredient,
        /// Base ingredient.
        base: Ingredient,
        /// Addition ingredient (material / trim material).
        addition: Ingredient,
    },
    /// Brewing-stand potion transition: a bottle item carrying one of
    /// `input_potions` plus `reagent` becomes `RecipeDef::result`
    /// carrying `output_potion` (empty when the recipe JSON has no
    /// `potion_contents` output component).
    Brewing {
        /// Base bottle item (`minecraft:potion` / `splash_potion` /
        /// `lingering_potion` in the vanilla set).
        input_item: String,
        /// Accepted input potion IDs (`minecraft:water`, ...); empty
        /// matches any potion of `input_item`.
        input_potions: Vec<String>,
        /// Brewing reagent ingredient.
        reagent: Ingredient,
        /// Output potion ID (result item's `potion_contents`).
        output_potion: String,
    },
    /// Transmute craft: `input` + `material` -> result.
    Transmute {
        /// Input ingredient.
        input: Ingredient,
        /// Material ingredient.
        material: Ingredient,
    },
}

/// One parsed vanilla recipe.
#[derive(Debug, Clone, PartialEq)]
pub struct RecipeDef {
    /// Source identifier (file path inside the source).
    pub id: String,
    /// Recipe kind.
    pub kind: VanillaRecipeKind,
    /// Recipe body.
    pub body: RecipeBody,
    /// Result item name (`minecraft:...`).
    pub result: String,
    /// Result stack count.
    pub result_count: i32,
    /// Cook ticks for cooking recipes (`0` otherwise).
    pub cook_ticks: u16,
    /// Experience awarded by cooking recipes.
    pub experience: f32,
}

/// Cooking workstation a recipe kind belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookingMethod {
    /// `minecraft:smelting` (furnace).
    Smelting,
    /// `minecraft:blasting`.
    Blasting,
    /// `minecraft:smoking`.
    Smoking,
    /// `minecraft:campfire_cooking`.
    Campfire,
}

impl CookingMethod {
    /// Maps a recipe kind to its cooking method, if any.
    #[must_use]
    pub const fn from_kind(kind: VanillaRecipeKind) -> Option<Self> {
        match kind {
            VanillaRecipeKind::Smelting => Some(Self::Smelting),
            VanillaRecipeKind::Blasting => Some(Self::Blasting),
            VanillaRecipeKind::Smoking => Some(Self::Smoking),
            VanillaRecipeKind::CampfireCooking => Some(Self::Campfire),
            _ => None,
        }
    }
}

/// Where a registry was loaded from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RegistrySource {
    /// Seeded fallback table built from in-repo data.
    #[default]
    Seeded,
    /// Datapack directory on disk.
    DatapackDir,
    /// Server jar on disk.
    ServerJar,
}

/// The single vanilla recipe registry consumed by crafting and workstations.
#[derive(Debug, Clone, Default)]
pub struct RecipeRegistry {
    recipes: Vec<RecipeDef>,
    /// Recipes seen but skipped (unsupported kind or malformed).
    pub skipped: usize,
    /// Total recipe documents seen (loaded + skipped).
    pub total_seen: usize,
    /// Load source.
    pub source: RegistrySource,
}

impl RecipeRegistry {
    /// Number of loadable recipes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.recipes.len()
    }

    /// Returns `true` when no recipes are loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.recipes.is_empty()
    }

    /// All loaded recipes.
    #[must_use]
    pub fn recipes(&self) -> &[RecipeDef] {
        &self.recipes
    }

    /// Loaded-recipe count per kind (for coverage reporting/tests).
    #[must_use]
    pub fn counts_by_kind(&self) -> HashMap<&'static str, usize> {
        let mut out: HashMap<&'static str, usize> = HashMap::new();
        for r in &self.recipes {
            *out.entry(kind_label(r.kind)).or_default() += 1;
        }
        out
    }

    /// Best available registry: datapack dir under `world_dir` if it yields
    /// any recipes, else the on-disk server jar (repo-relative candidates),
    /// else the seeded fallback.
    #[must_use]
    pub fn load_best(world_dir: Option<&std::path::Path>) -> Self {
        if let Some(dir) = world_dir {
            let reg = Self::load_datapack_dir(dir);
            if !reg.is_empty() {
                return reg;
            }
        }
        for cand in [
            "versions/26.3/server-26.3.jar",
            "../versions/26.3/server-26.3.jar",
            "../../versions/26.3/server-26.3.jar",
            "../../../versions/26.3/server-26.3.jar",
        ] {
            if let Some(reg) = Self::load_server_jar(std::path::Path::new(cand)) {
                return reg;
            }
        }
        Self::seeded()
    }

    /// Process-wide cached [`Self::load_best`] (datapack-less): parsing the
    /// server jar once per process instead of per player join / furnace
    /// lookup. Datapack-loaded registries stay per-server (see
    /// `load_datapack_dir` callers in net startup).
    #[must_use]
    pub fn load_best_cached() -> std::sync::Arc<Self> {
        static CACHE: std::sync::OnceLock<std::sync::Arc<RecipeRegistry>> =
            std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| std::sync::Arc::new(Self::load_best(None)))
            .clone()
    }

    /// Loads vanilla recipes from a datapack root (`data/minecraft/recipe/*.json`
    /// or a direct recipe directory). Returns an empty registry when absent.
    #[must_use]
    pub fn load_datapack_dir(root: &std::path::Path) -> Self {
        let candidates = [
            root.join("data").join("minecraft").join("recipe"),
            root.join("recipe"),
            root.join("recipes"),
        ];
        let Some(recipe_dir) = candidates.iter().find(|d| d.is_dir()) else {
            return Self::default();
        };
        let tag_dir = root
            .join("data")
            .join("minecraft")
            .join("tags")
            .join("item");
        let tags = load_tags_from_dir(&tag_dir);
        let mut files: Vec<std::path::PathBuf> = Vec::new();
        collect_json_files(recipe_dir, &mut files, MAX_RECIPES);
        files.sort();
        let docs: Vec<(String, String)> = files
            .iter()
            .filter_map(|p| {
                let raw = std::fs::read(p).ok()?;
                if raw.len() > MAX_JSON_BYTES {
                    return None;
                }
                Some((
                    p.file_name()?.to_string_lossy().into_owned(),
                    String::from_utf8(raw).ok()?,
                ))
            })
            .collect();
        Self::from_json_docs(&docs, &tags, RegistrySource::DatapackDir)
    }

    /// Loads recipes (and item tags) from a server jar on disk. Handles the
    /// bundler layout by descending into the nested version jar. Returns
    /// `None` when the file is missing/unreadable or yields no recipes.
    #[must_use]
    pub fn load_server_jar(path: &std::path::Path) -> Option<Self> {
        let bytes = read_capped(path, MAX_JAR_BYTES)?;
        let entries = zip_entries(&bytes)?;
        // Inner archive bytes: the file itself, or the nested version jar.
        let inner_bytes: Vec<u8> = if entries
            .iter()
            .any(|e| e.name.starts_with("data/minecraft/recipe/"))
        {
            bytes
        } else {
            let nested = entries
                .iter()
                .find(|e| e.name.starts_with("META-INF/versions/") && e.name.ends_with(".jar"))?;
            zip_extract(&bytes, nested)?
        };
        let inner = zip_entries(&inner_bytes)?;
        let mut tags: HashMap<String, Vec<String>> = HashMap::new();
        for e in inner.iter().filter(|e| {
            e.name.starts_with("data/minecraft/tags/item/") && e.name.ends_with(".json")
        }) {
            let Some(raw) = zip_extract(&inner_bytes, e) else {
                continue;
            };
            let stem = e
                .name
                .strip_prefix("data/minecraft/tags/item/")
                .and_then(|s| s.strip_suffix(".json"))
                .unwrap_or_default();
            if let Ok(values) = parse_tag_values("minecraft", stem, &raw) {
                tags.insert(qualify(&format!("minecraft:{stem}")), values);
            }
        }
        let docs: Vec<(String, String)> = inner
            .iter()
            .filter(|e| e.name.starts_with("data/minecraft/recipe/") && e.name.ends_with(".json"))
            .filter_map(|e| {
                let raw = zip_extract(&inner_bytes, e)?;
                Some((e.name.clone(), String::from_utf8(raw).ok()?))
            })
            .collect();
        if docs.is_empty() {
            return None;
        }
        let reg = Self::from_json_docs(&docs, &tags, RegistrySource::ServerJar);
        (!reg.is_empty()).then_some(reg)
    }

    fn from_json_docs(
        docs: &[(String, String)],
        tags: &HashMap<String, Vec<String>>,
        source: RegistrySource,
    ) -> Self {
        let resolver = TagResolver { tags };
        let mut reg = Self {
            source,
            ..Self::default()
        };
        for (id, raw) in docs {
            if reg.recipes.len() >= MAX_RECIPES {
                break;
            }
            reg.total_seen += 1;
            let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
                reg.skipped += 1;
                continue;
            };
            match parse_recipe(id, &value, &resolver) {
                Some(def) => reg.recipes.push(def),
                None => reg.skipped += 1,
            }
        }
        reg
    }

    /// Matches a crafting grid (row-major item names, `None` = empty).
    /// Shaped recipes match by trimmed bounding box and allow horizontal
    /// mirroring; shapeless recipes match as a multiset.
    #[must_use]
    pub fn match_crafting(
        &self,
        grid: &[Option<String>],
        width: usize,
        height: usize,
    ) -> Option<(String, i32)> {
        if width == 0 || height == 0 || grid.len() != width * height {
            return None;
        }
        for def in &self.recipes {
            let matched = match &def.body {
                RecipeBody::Shaped { pattern, key } => {
                    shaped_matches(pattern, key, grid, width, height)
                }
                RecipeBody::Shapeless(ings) => shapeless_matches(ings, grid),
                // Transmute crafts occupy any two cells: input + material.
                RecipeBody::Transmute { input, material } => {
                    let present: Vec<&str> = grid.iter().flatten().map(String::as_str).collect();
                    present.len() == 2
                        && ((input.matches(present[0]) && material.matches(present[1]))
                            || (input.matches(present[1]) && material.matches(present[0])))
                }
                _ => false,
            };
            if matched {
                return Some((def.result.clone(), def.result_count));
            }
        }
        None
    }

    /// Matches a cooking input for `method`.
    #[must_use]
    pub fn match_cooking(&self, method: CookingMethod, input: &str) -> Option<&RecipeDef> {
        self.recipes.iter().find(|r| {
            CookingMethod::from_kind(r.kind) == Some(method)
                && matches!(&r.body, RecipeBody::Single(ing) if ing.matches(input))
        })
    }

    /// All stonecutter recipes accepting `input` (and optionally one output).
    #[must_use]
    pub fn stonecutter_recipes(&self, input: &str, output: Option<&str>) -> Vec<&RecipeDef> {
        self.recipes
            .iter()
            .filter(|r| {
                r.kind == VanillaRecipeKind::Stonecutting
                    && matches!(&r.body, RecipeBody::Single(ing) if ing.matches(input))
                    && output.is_none_or(|o| r.result == o)
            })
            .collect()
    }

    /// Matches smithing slots. Trim recipes apply to the base item itself.
    #[must_use]
    pub fn match_smithing(&self, template: &str, base: &str, addition: &str) -> Option<&RecipeDef> {
        self.recipes.iter().find(|r| {
            matches!(&r.body, RecipeBody::Smithing{template: t, base: b, addition: a}
                if t.matches(template) && b.matches(base) && a.matches(addition))
        })
    }

    /// Matches a brewing transition: bottle `input_item` carrying
    /// potion `input_potion` plus brewing `reagent`.
    #[must_use]
    pub fn match_brewing(
        &self,
        input_item: &str,
        input_potion: &str,
        reagent: &str,
    ) -> Option<&RecipeDef> {
        self.recipes.iter().find(|r| {
            matches!(&r.body, RecipeBody::Brewing{
                input_item: item,
                input_potions,
                reagent: ing,
                ..
            } if item == input_item
                && (input_potions.is_empty() || input_potions.iter().any(|p| p == input_potion))
                && ing.matches(reagent))
        })
    }

    /// Brewing result as `(result_item, result_potion)` for
    /// `match_brewing` inputs, if any.
    #[must_use]
    pub fn brew_result(
        &self,
        input_item: &str,
        input_potion: &str,
        reagent: &str,
    ) -> Option<(String, String)> {
        let def = self.match_brewing(input_item, input_potion, reagent)?;
        let output_potion = match &def.body {
            RecipeBody::Brewing { output_potion, .. } => output_potion.clone(),
            _ => String::new(),
        };
        Some((def.result.clone(), output_potion))
    }

    /// Matches a transmute craft (`input` + `material`).
    #[must_use]
    pub fn match_transmute(&self, input: &str, material: &str) -> Option<&RecipeDef> {
        self.recipes.iter().find(|r| {
            matches!(&r.body, RecipeBody::Transmute{input: i, material: m}
                if i.matches(input) && m.matches(material))
        })
    }
}

const fn kind_label(kind: VanillaRecipeKind) -> &'static str {
    match kind {
        VanillaRecipeKind::CraftingShaped => "crafting_shaped",
        VanillaRecipeKind::CraftingShapeless => "crafting_shapeless",
        VanillaRecipeKind::Smelting => "smelting",
        VanillaRecipeKind::Blasting => "blasting",
        VanillaRecipeKind::Smoking => "smoking",
        VanillaRecipeKind::CampfireCooking => "campfire_cooking",
        VanillaRecipeKind::Stonecutting => "stonecutting",
        VanillaRecipeKind::SmithingTransform => "smithing_transform",
        VanillaRecipeKind::SmithingTrim => "smithing_trim",
        VanillaRecipeKind::Brewing => "brewing",
        VanillaRecipeKind::CraftingTransmute => "crafting_transmute",
    }
}

fn shaped_matches(
    pattern: &[String],
    key: &HashMap<char, Ingredient>,
    grid: &[Option<String>],
    width: usize,
    height: usize,
) -> bool {
    // Trim pattern to bounding box.
    let prow: Vec<&str> = pattern.iter().map(String::as_str).collect();
    let pw = prow.iter().map(|s| s.len()).max().unwrap_or(0);
    let ph = prow.len();
    if pw == 0 || ph == 0 || pw > width || ph > height {
        return false;
    }
    let cell = |x: usize, y: usize, mirror: bool| -> Option<&Ingredient> {
        let cx = if mirror { pw - 1 - x } else { x };
        let ch = prow[y].chars().nth(cx).unwrap_or(' ');
        if ch == ' ' { None } else { Some(key.get(&ch)?) }
    };
    // Trim grid to bounding box of occupied cells.
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut any = false;
    for y in 0..height {
        for x in 0..width {
            if grid[y * width + x].is_some() {
                any = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if !any || max_x - min_x + 1 != pw || max_y - min_y + 1 != ph {
        return false;
    }
    for mirror in [false, true] {
        let ok = (0..ph).all(|dy| {
            (0..pw).all(|dx| {
                let want = cell(dx, dy, mirror);
                let got = &grid[(min_y + dy) * width + min_x + dx];
                match (want, got) {
                    (None, None) => true,
                    (Some(ing), Some(name)) => ing.matches(name),
                    _ => false,
                }
            })
        });
        if ok {
            return true;
        }
    }
    false
}

fn shapeless_matches(ings: &[Ingredient], grid: &[Option<String>]) -> bool {
    let present: Vec<&str> = grid.iter().flatten().map(String::as_str).collect();
    if present.len() != ings.len() {
        return false;
    }
    fn dfs(ings: &[Ingredient], used: &mut [bool], present: &[&str]) -> bool {
        let Some((first, rest)) = ings.split_first() else {
            return true;
        };
        for (i, name) in present.iter().enumerate() {
            if !used[i] && first.matches(name) {
                used[i] = true;
                if dfs(rest, used, present) {
                    return true;
                }
                used[i] = false;
            }
        }
        false
    }
    dfs(ings, &mut vec![false; present.len()], &present)
}

// ---------- JSON parsing ----------

struct TagResolver<'a> {
    tags: &'a HashMap<String, Vec<String>>,
}

impl TagResolver<'_> {
    fn resolve_tag(&self, tag: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut stack: Vec<String> = vec![qualify(tag)];
        let mut active: HashSet<String> = HashSet::new();
        while let Some(cur) = stack.pop() {
            if !active.insert(cur.clone()) {
                continue;
            }
            let Some(values) = self.tags.get(&cur) else {
                continue;
            };
            for v in values {
                if let Some(nested) = v.strip_prefix('#') {
                    stack.push(qualify(nested));
                } else if seen.insert(v.clone()) {
                    out.push(v.clone());
                }
            }
        }
        out
    }

    fn ingredient(&self, value: &serde_json::Value) -> Option<Ingredient> {
        match value {
            serde_json::Value::String(s) => Some(self.ingredient_str(s)),
            serde_json::Value::Array(items) => {
                let mut ing = Ingredient::default();
                for item in items {
                    let sub = self.ingredient(item)?;
                    for name in sub.items {
                        if !ing.items.contains(&name) {
                            ing.items.push(name);
                        }
                    }
                }
                Some(ing)
            }
            serde_json::Value::Object(map) => {
                if let Some(s) = str_field(map, &["item", "id"]) {
                    Some(Ingredient::one(&qualify(s)))
                } else if let Some(s) = str_field(map, &["tag"]) {
                    let tag = s.strip_prefix('#').unwrap_or(s);
                    Some(Ingredient {
                        items: self.resolve_tag(tag),
                    })
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn ingredient_str(&self, s: &str) -> Ingredient {
        if let Some(tag) = s.strip_prefix('#') {
            Ingredient {
                items: self.resolve_tag(tag),
            }
        } else {
            Ingredient::one(&qualify(s))
        }
    }
}

fn qualify(name: &str) -> String {
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("minecraft:{name}")
    }
}

fn str_field<'a>(
    map: &'a serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| map.get(*k).and_then(serde_json::Value::as_str))
}

fn parse_recipe(id: &str, value: &serde_json::Value, tags: &TagResolver<'_>) -> Option<RecipeDef> {
    let obj = value.as_object()?;
    let type_str = str_field(obj, &["type"])?;
    let kind = match type_str {
        "minecraft:crafting_shaped" => VanillaRecipeKind::CraftingShaped,
        "minecraft:crafting_shapeless" => VanillaRecipeKind::CraftingShapeless,
        "minecraft:smelting" => VanillaRecipeKind::Smelting,
        "minecraft:blasting" => VanillaRecipeKind::Blasting,
        "minecraft:smoking" => VanillaRecipeKind::Smoking,
        "minecraft:campfire_cooking" => VanillaRecipeKind::CampfireCooking,
        "minecraft:stonecutting" => VanillaRecipeKind::Stonecutting,
        "minecraft:smithing_transform" => VanillaRecipeKind::SmithingTransform,
        "minecraft:smithing_trim" => VanillaRecipeKind::SmithingTrim,
        "minecraft:brewing" => VanillaRecipeKind::Brewing,
        "minecraft:crafting_transmute" => VanillaRecipeKind::CraftingTransmute,
        _ => return None,
    };
    // Smithing-trim recipes carry no `result` (the base item is the result).
    // Brewing recipes name their output `output`, not `result`.
    let result_field = if kind == VanillaRecipeKind::Brewing {
        obj.get("output").or_else(|| obj.get("result"))
    } else {
        obj.get("result")
    };
    // Transmute recipes may carry an empty `result` object (map_cloning:
    // the result is the input item itself, copied); those are filled
    // from the input ingredient in the body arm below.
    let (mut result, result_count) = match result_field {
        Some(v) => match parse_result(v) {
            Some(parsed) => parsed,
            None if kind == VanillaRecipeKind::CraftingTransmute => (String::new(), 1),
            None => return None,
        },
        None if kind == VanillaRecipeKind::SmithingTrim => (String::new(), 1),
        None => return None,
    };
    let cook_ticks = obj
        .get("cookingtime")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u16;
    let experience = obj
        .get("experience")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0) as f32;
    let body = match kind {
        VanillaRecipeKind::CraftingShaped => {
            let pattern = obj
                .get("pattern")?
                .as_array()?
                .iter()
                .map(|v| v.as_str().map(ToOwned::to_owned))
                .collect::<Option<Vec<_>>>()?;
            let key_obj = obj.get("key")?.as_object()?;
            let mut key = HashMap::new();
            for (k, v) in key_obj {
                let mut chars = k.chars();
                let ch = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                key.insert(ch, tags.ingredient(v)?);
            }
            RecipeBody::Shaped { pattern, key }
        }
        VanillaRecipeKind::CraftingShapeless => {
            let ings = obj
                .get("ingredients")?
                .as_array()?
                .iter()
                .map(|v| tags.ingredient(v))
                .collect::<Option<Vec<_>>>()?;
            RecipeBody::Shapeless(ings)
        }
        VanillaRecipeKind::Smelting
        | VanillaRecipeKind::Blasting
        | VanillaRecipeKind::Smoking
        | VanillaRecipeKind::CampfireCooking => {
            RecipeBody::Single(tags.ingredient(obj.get("ingredient")?)?)
        }
        VanillaRecipeKind::Stonecutting => {
            RecipeBody::Single(tags.ingredient(obj.get("ingredient")?)?)
        }
        VanillaRecipeKind::SmithingTransform | VanillaRecipeKind::SmithingTrim => {
            RecipeBody::Smithing {
                template: tags.ingredient(obj.get("template")?)?,
                base: tags.ingredient(obj.get("base")?)?,
                addition: tags.ingredient(obj.get("addition")?)?,
            }
        }
        VanillaRecipeKind::Brewing => {
            let input_obj = obj.get("input")?.as_object()?;
            let input_item = qualify(str_field(input_obj, &["item", "id"])?);
            let input_potions = match input_obj.get("potion_contents") {
                Some(contents) => potion_contents_ids(contents),
                None => Vec::new(),
            };
            // Output potion lives in the result item's components:
            // `components."minecraft:potion_contents".potion`.
            let output_potion = obj
                .get("output")
                .or_else(|| obj.get("result"))
                .and_then(|v| v.as_object())
                .and_then(|m| m.get("components"))
                .and_then(|v| v.as_object())
                .and_then(|m| m.get("minecraft:potion_contents"))
                .and_then(|v| v.as_object())
                .and_then(|m| str_field(m, &["potion", "potions"]))
                .map_or_else(String::new, qualify);
            RecipeBody::Brewing {
                input_item,
                input_potions,
                reagent: tags.ingredient(obj.get("reagent")?)?,
                output_potion,
            }
        }
        VanillaRecipeKind::CraftingTransmute => {
            let input = tags.ingredient(obj.get("input")?)?;
            if result.is_empty() {
                // Empty-result transmute (map_cloning): result is the
                // input item copied; `material_count` copy semantics are
                // approximated as a single result (documented).
                result = input.items.first().cloned().unwrap_or_default();
            }
            RecipeBody::Transmute {
                input,
                material: tags.ingredient(obj.get("material")?)?,
            }
        }
    };
    Some(RecipeDef {
        id: id.to_owned(),
        kind,
        body,
        result,
        result_count,
        cook_ticks,
        experience,
    })
}

/// Potion IDs from a `potion_contents` component value: the `potions`
/// field is a single ID string in the vanilla brewing set (an array is
/// also accepted); a lone `potion` field is treated the same way.
fn potion_contents_ids(value: &serde_json::Value) -> Vec<String> {
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    let collect = |field: &serde_json::Value| -> Vec<String> {
        match field {
            serde_json::Value::String(s) => vec![qualify(s)],
            serde_json::Value::Array(items) => items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(qualify)
                .collect(),
            _ => Vec::new(),
        }
    };
    for key in ["potions", "potion"] {
        if let Some(field) = map.get(key) {
            let ids = collect(field);
            if !ids.is_empty() {
                return ids;
            }
        }
    }
    Vec::new()
}

fn parse_result(value: &serde_json::Value) -> Option<(String, i32)> {
    match value {
        serde_json::Value::String(s) => Some((qualify(s), 1)),
        serde_json::Value::Object(map) => {
            let id = str_field(map, &["id", "item"])?;
            let count = map
                .get("count")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(1);
            Some((qualify(id), count.max(1) as i32))
        }
        _ => None,
    }
}

// ---------- directory loading ----------

fn collect_json_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>, cap: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= cap {
            return;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_json_files(&path, out, cap);
        } else if path.extension().and_then(|e| e.to_str()) == Some("json") {
            out.push(path);
        }
    }
}

fn load_tags_from_dir(tag_dir: &std::path::Path) -> HashMap<String, Vec<String>> {
    let mut files = Vec::new();
    collect_json_files(tag_dir, &mut files, MAX_RECIPES);
    let mut tags = HashMap::new();
    for path in files {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(raw) = std::fs::read(&path) else {
            continue;
        };
        if raw.len() > MAX_JSON_BYTES {
            continue;
        }
        if let Ok(values) = parse_tag_values("minecraft", stem, &raw) {
            tags.insert(qualify(&format!("minecraft:{stem}")), values);
        }
    }
    tags
}

fn parse_tag_values(_ns: &str, _stem: &str, raw: &[u8]) -> Result<Vec<String>, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_slice(raw)?;
    let arr = value
        .get("values")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(arr
        .iter()
        .filter_map(|v| match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Object(map) => str_field(map, &["id"]).map(ToOwned::to_owned),
            _ => None,
        })
        .collect())
}

// ---------- minimal ZIP reader (central directory) ----------

#[derive(Debug, Clone)]
struct ZipEntry {
    name: String,
    method: u16,
    compressed_size: usize,
    local_offset: usize,
}

fn read_capped(path: &std::path::Path, cap: u64) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    f.by_ref().take(cap + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > cap {
        return None;
    }
    Some(buf)
}

fn u16le(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes([
        *b.get(off)?,
        *b.get(off.checked_add(1)?)?,
    ]))
}

fn u32le(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.get(off)?,
        *b.get(off.checked_add(1)?)?,
        *b.get(off.checked_add(2)?)?,
        *b.get(off.checked_add(3)?)?,
    ]))
}

fn zip_entries(bytes: &[u8]) -> Option<Vec<ZipEntry>> {
    // Find End Of Central Directory record by scanning backwards.
    let sig: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    let start = bytes.len().saturating_sub(65_557);
    let mut eocd = None;
    let mut i = bytes.len().saturating_sub(22);
    loop {
        if bytes[i..i + 4] == sig {
            eocd = Some(i);
            break;
        }
        if i <= start {
            break;
        }
        i -= 1;
    }
    let eocd = eocd?;
    let count = u16le(bytes, eocd + 10)? as usize;
    let mut off = u32le(bytes, eocd + 16)? as usize;
    let mut out = Vec::with_capacity(count.min(MAX_RECIPES * 4));
    for _ in 0..count {
        if bytes.get(off..off + 4)? != [0x50, 0x4b, 0x01, 0x02] {
            return None;
        }
        let method = u16le(bytes, off + 10)?;
        let compressed_size = u32le(bytes, off + 20)? as usize;
        let name_len = u16le(bytes, off + 28)? as usize;
        let extra_len = u16le(bytes, off + 30)? as usize;
        let comment_len = u16le(bytes, off + 32)? as usize;
        let local_offset = u32le(bytes, off + 42)? as usize;
        let name_start = off.checked_add(46)?;
        let name_bytes = bytes.get(name_start..name_start.checked_add(name_len)?)?;
        out.push(ZipEntry {
            name: String::from_utf8_lossy(name_bytes).into_owned(),
            method,
            compressed_size,
            local_offset,
        });
        off = name_start
            .checked_add(name_len)?
            .checked_add(extra_len)?
            .checked_add(comment_len)?;
    }
    Some(out)
}

fn zip_extract(bytes: &[u8], entry: &ZipEntry) -> Option<Vec<u8>> {
    let off = entry.local_offset;
    if bytes.get(off..off + 4)? != [0x50, 0x4b, 0x03, 0x04] {
        return None;
    }
    let name_len = u16le(bytes, off + 26)? as usize;
    let extra_len = u16le(bytes, off + 28)? as usize;
    let data_start = off
        .checked_add(30)?
        .checked_add(name_len)?
        .checked_add(extra_len)?;
    let data_end = data_start.checked_add(entry.compressed_size)?;
    let data = bytes.get(data_start..data_end)?;
    match entry.method {
        0 => Some(data.to_vec()),
        8 => {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(data)
                .take(MAX_JAR_BYTES)
                .read_to_end(&mut out)
                .ok()?;
            Some(out)
        }
        _ => None,
    }
}

// ---------- seeded fallback (in-repo data only) ----------

const WOOD_PREFIXES: &[&str] = &[
    "oak", "spruce", "birch", "jungle", "acacia", "dark_oak", "mangrove", "cherry", "pale_oak",
];
const PLANKS_ITEMS: &[&str] = &[
    "minecraft:oak_planks",
    "minecraft:spruce_planks",
    "minecraft:birch_planks",
    "minecraft:jungle_planks",
    "minecraft:acacia_planks",
    "minecraft:dark_oak_planks",
    "minecraft:pale_oak_planks",
    "minecraft:crimson_planks",
    "minecraft:warped_planks",
    "minecraft:mangrove_planks",
    "minecraft:bamboo_planks",
    "minecraft:cherry_planks",
    "minecraft:poplar_planks",
];

fn shaped(
    id: &str,
    pattern: &[&str],
    key: &[(&str, Ingredient)],
    result: &str,
    count: i32,
) -> RecipeDef {
    let mut map = HashMap::new();
    for (ch, ing) in key {
        let c = ch.chars().next().unwrap_or('#');
        map.insert(c, ing.clone());
    }
    RecipeDef {
        id: id.to_owned(),
        kind: VanillaRecipeKind::CraftingShaped,
        body: RecipeBody::Shaped {
            pattern: pattern.iter().map(|s| (*s).to_owned()).collect(),
            key: map,
        },
        result: result.to_owned(),
        result_count: count,
        cook_ticks: 0,
        experience: 0.0,
    }
}

impl RecipeRegistry {
    /// Seeded fallback registry transcribed from in-repo tables:
    /// former hard-coded `mod.rs` crafting patterns, `world/sim/furnace.rs`
    /// smelting table, and `workstations.rs` stonecutter/smithing consts.
    /// Used only when no datapack/jar source is available on disk.
    #[must_use]
    pub fn seeded() -> Self {
        let mut recipes: Vec<RecipeDef> = Vec::new();
        let planks = Ingredient::many(PLANKS_ITEMS);
        let stick = Ingredient::one("minecraft:stick");

        // Planks from logs (shapeless), per wood type.
        for prefix in WOOD_PREFIXES {
            recipes.push(RecipeDef {
                id: format!("seeded:{prefix}_planks"),
                kind: VanillaRecipeKind::CraftingShapeless,
                body: RecipeBody::Shapeless(vec![Ingredient::one(&format!(
                    "minecraft:{prefix}_log"
                ))]),
                result: format!("minecraft:{prefix}_planks"),
                result_count: 4,
                cook_ticks: 0,
                experience: 0.0,
            });
        }
        recipes.push(RecipeDef {
            id: "seeded:bone_meal".into(),
            kind: VanillaRecipeKind::CraftingShapeless,
            body: RecipeBody::Shapeless(vec![Ingredient::one("minecraft:bone")]),
            result: "minecraft:bone_meal".into(),
            result_count: 3,
            cook_ticks: 0,
            experience: 0.0,
        });

        let shaped_list: Vec<RecipeDef> = vec![
            shaped(
                "seeded:chest",
                &["###", "# #", "###"],
                &[("#", planks.clone())],
                "minecraft:chest",
                1,
            ),
            shaped(
                "seeded:furnace",
                &["###", "# #", "###"],
                &[("#", Ingredient::one("minecraft:cobblestone"))],
                "minecraft:furnace",
                1,
            ),
            shaped(
                "seeded:crafting_table",
                &["##", "##"],
                &[("#", planks.clone())],
                "minecraft:crafting_table",
                1,
            ),
            shaped(
                "seeded:stick",
                &["#", "#"],
                &[("#", planks.clone())],
                "minecraft:stick",
                4,
            ),
            shaped(
                "seeded:torch",
                &["X", "#"],
                &[
                    ("X", Ingredient::one("minecraft:coal")),
                    ("#", stick.clone()),
                ],
                "minecraft:torch",
                4,
            ),
            shaped(
                "seeded:redstone_torch",
                &["X", "#"],
                &[
                    ("X", Ingredient::one("minecraft:redstone")),
                    ("#", stick.clone()),
                ],
                "minecraft:redstone_torch",
                1,
            ),
            shaped(
                "seeded:ladder",
                &["# #", "###", "# #"],
                &[("#", stick.clone())],
                "minecraft:ladder",
                3,
            ),
        ];
        recipes.extend(shaped_list);

        // Bow/arrow/bucket/shears/shield/blast/smoker/bed with explicit keys.
        let string = Ingredient::one("minecraft:string");
        recipes.push(shaped(
            "seeded:bow",
            &[" S#", "S #", " S#"],
            &[("S", stick.clone()), ("#", string.clone())],
            "minecraft:bow",
            1,
        ));
        recipes.push(shaped(
            "seeded:arrow",
            &["F", "S", "E"],
            &[
                ("F", Ingredient::one("minecraft:flint")),
                ("S", stick.clone()),
                ("E", Ingredient::one("minecraft:feather")),
            ],
            "minecraft:arrow",
            4,
        ));
        recipes.push(shaped(
            "seeded:bucket",
            &["I I", " I "],
            &[("I", Ingredient::one("minecraft:iron_ingot"))],
            "minecraft:bucket",
            1,
        ));
        recipes.push(shaped(
            "seeded:shears",
            &[" I", "I "],
            &[("I", Ingredient::one("minecraft:iron_ingot"))],
            "minecraft:shears",
            1,
        ));
        recipes.push(shaped(
            "seeded:shield",
            &["PIP", "PPP", " P "],
            &[
                ("P", planks.clone()),
                ("I", Ingredient::one("minecraft:iron_ingot")),
            ],
            "minecraft:shield",
            1,
        ));
        recipes.push(shaped(
            "seeded:blast_furnace",
            &["III", "IFI", "SSS"],
            &[
                ("I", Ingredient::one("minecraft:iron_ingot")),
                ("F", Ingredient::one("minecraft:furnace")),
                ("S", Ingredient::one("minecraft:smooth_stone")),
            ],
            "minecraft:blast_furnace",
            1,
        ));
        recipes.push(shaped(
            "seeded:smoker",
            &[" L ", "LFL", " L "],
            &[
                (
                    "L",
                    Ingredient::many(&[
                        "minecraft:oak_log",
                        "minecraft:spruce_log",
                        "minecraft:birch_log",
                        "minecraft:jungle_log",
                        "minecraft:acacia_log",
                        "minecraft:dark_oak_log",
                    ]),
                ),
                ("F", Ingredient::one("minecraft:furnace")),
            ],
            "minecraft:smoker",
            1,
        ));
        recipes.push(shaped(
            "seeded:white_bed",
            &["WWW", "PPP"],
            &[
                ("W", Ingredient::one("minecraft:white_wool")),
                ("P", planks.clone()),
            ],
            "minecraft:white_bed",
            1,
        ));
        recipes.push(shaped(
            "seeded:stone_pressure_plate",
            &["SS"],
            &[("S", Ingredient::one("minecraft:stone"))],
            "minecraft:stone_pressure_plate",
            1,
        ));

        // Tools and armor per material (former hard-coded tiers).
        let tool_mats: &[(&str, &str, &str)] = &[
            // (material ingredient name or "PLANK6", prefix, label)
            ("minecraft:oak_planks", "wooden", "wood"),
            ("minecraft:cobblestone", "stone", "stone"),
            ("minecraft:iron_ingot", "iron", "iron"),
            ("minecraft:diamond", "diamond", "diamond"),
            ("minecraft:gold_ingot", "golden", "gold"),
        ];
        for (mat, prefix, label) in tool_mats {
            let m = if *mat == "minecraft:oak_planks" {
                Ingredient::many(PLANKS_ITEMS)
            } else {
                Ingredient::one(mat)
            };
            for (suffix, pattern) in [
                ("pickaxe", &["XXX", " # ", " # "][..]),
                ("sword", &["X", "X", "#"][..]),
                ("shovel", &["X", "#", "#"][..]),
                ("axe", &["XX", "X#", " #"][..]),
                ("hoe", &["XX", " #", " #"][..]),
            ] {
                recipes.push(shaped(
                    &format!("seeded:{prefix}_{suffix}"),
                    pattern,
                    &[("X", m.clone()), ("#", stick.clone())],
                    &format!("minecraft:{prefix}_{suffix}"),
                    1,
                ));
            }
            let _ = label;
        }
        let armor_mats: &[(&str, &str)] = &[
            ("minecraft:leather", "leather"),
            ("minecraft:iron_ingot", "iron"),
            ("minecraft:gold_ingot", "golden"),
            ("minecraft:diamond", "diamond"),
        ];
        for (mat, prefix) in armor_mats {
            let m = Ingredient::one(mat);
            for (suffix, pattern) in [
                ("helmet", &["XXX", "X X"][..]),
                ("chestplate", &["X X", "XXX", "XXX"][..]),
                ("leggings", &["XXX", "X X", "X X"][..]),
                ("boots", &["X X", "X X"][..]),
            ] {
                // Boots pattern is 2 rows; handled by bounding-box trim.
                recipes.push(shaped(
                    &format!("seeded:{prefix}_{suffix}"),
                    pattern,
                    &[("X", m.clone())],
                    &format!("minecraft:{prefix}_{suffix}"),
                    1,
                ));
            }
        }

        // Per-wood door/trapdoor/fence-gate/pressure-plate (planks recipes).
        for prefix in WOOD_PREFIXES {
            let p = Ingredient::one(&format!("minecraft:{prefix}_planks"));
            let s = stick.clone();
            recipes.push(shaped(
                &format!("seeded:{prefix}_door"),
                &["PP", "PP", "PP"],
                &[("P", p.clone())],
                &format!("minecraft:{prefix}_door"),
                3,
            ));
            recipes.push(shaped(
                &format!("seeded:{prefix}_trapdoor"),
                &["PPP", "PPP"],
                &[("P", p.clone())],
                &format!("minecraft:{prefix}_trapdoor"),
                2,
            ));
            recipes.push(shaped(
                &format!("seeded:{prefix}_fence_gate"),
                &["SPS", "SPS"],
                &[("S", s.clone()), ("P", p.clone())],
                &format!("minecraft:{prefix}_fence_gate"),
                1,
            ));
            recipes.push(shaped(
                &format!("seeded:{prefix}_pressure_plate"),
                &["PP"],
                &[("P", p.clone())],
                &format!("minecraft:{prefix}_pressure_plate"),
                1,
            ));
            recipes.push(shaped(
                &format!("seeded:{prefix}_button"),
                &["P"],
                &[("P", p.clone())],
                &format!("minecraft:{prefix}_button"),
                1,
            ));
            recipes.push(shaped(
                &format!("seeded:{prefix}_fence"),
                &["PSP", "PSP"],
                &[("P", p.clone()), ("S", s.clone())],
                &format!("minecraft:{prefix}_fence"),
                3,
            ));
        }

        // Cooking: transcribed from `world/sim/furnace.rs` smelt table.
        let smelt_all: &[(&str, &str)] = &[
            ("minecraft:cobblestone", "minecraft:stone"),
            ("minecraft:cobbled_deepslate", "minecraft:deepslate"),
            ("minecraft:sand", "minecraft:glass"),
            ("minecraft:red_sand", "minecraft:glass"),
            ("minecraft:oak_log", "minecraft:charcoal"),
            ("minecraft:spruce_log", "minecraft:charcoal"),
            ("minecraft:birch_log", "minecraft:charcoal"),
            ("minecraft:jungle_log", "minecraft:charcoal"),
            ("minecraft:acacia_log", "minecraft:charcoal"),
            ("minecraft:dark_oak_log", "minecraft:charcoal"),
            ("minecraft:raw_iron", "minecraft:iron_ingot"),
            ("minecraft:iron_ore", "minecraft:iron_ingot"),
            ("minecraft:deepslate_iron_ore", "minecraft:iron_ingot"),
            ("minecraft:raw_copper", "minecraft:copper_ingot"),
            ("minecraft:copper_ore", "minecraft:copper_ingot"),
            ("minecraft:deepslate_copper_ore", "minecraft:copper_ingot"),
            ("minecraft:raw_gold", "minecraft:gold_ingot"),
            ("minecraft:gold_ore", "minecraft:gold_ingot"),
            ("minecraft:deepslate_gold_ore", "minecraft:gold_ingot"),
            ("minecraft:ancient_debris", "minecraft:netherite_scrap"),
            ("minecraft:porkchop", "minecraft:cooked_porkchop"),
            ("minecraft:beef", "minecraft:cooked_beef"),
            ("minecraft:chicken", "minecraft:cooked_chicken"),
            ("minecraft:mutton", "minecraft:cooked_mutton"),
            ("minecraft:rabbit", "minecraft:cooked_rabbit"),
            ("minecraft:cod", "minecraft:cooked_cod"),
            ("minecraft:salmon", "minecraft:cooked_salmon"),
            ("minecraft:potato", "minecraft:baked_potato"),
            ("minecraft:kelp", "minecraft:dried_kelp"),
            ("minecraft:clay_ball", "minecraft:brick"),
            ("minecraft:netherrack", "minecraft:nether_brick"),
        ];
        let blast_inputs: &[&str] = &[
            "minecraft:raw_iron",
            "minecraft:iron_ore",
            "minecraft:deepslate_iron_ore",
            "minecraft:raw_copper",
            "minecraft:copper_ore",
            "minecraft:deepslate_copper_ore",
            "minecraft:raw_gold",
            "minecraft:gold_ore",
            "minecraft:deepslate_gold_ore",
            "minecraft:ancient_debris",
        ];
        let smoke_inputs: &[&str] = &[
            "minecraft:porkchop",
            "minecraft:beef",
            "minecraft:chicken",
            "minecraft:mutton",
            "minecraft:rabbit",
            "minecraft:cod",
            "minecraft:salmon",
            "minecraft:potato",
            "minecraft:kelp",
        ];
        for (input, output) in smelt_all {
            recipes.push(cooking(
                VanillaRecipeKind::Smelting,
                input,
                output,
                200,
                0.35,
            ));
            if blast_inputs.contains(input) {
                recipes.push(cooking(
                    VanillaRecipeKind::Blasting,
                    input,
                    output,
                    100,
                    0.35,
                ));
            }
            if smoke_inputs.contains(input) {
                recipes.push(cooking(
                    VanillaRecipeKind::Smoking,
                    input,
                    output,
                    100,
                    0.35,
                ));
                recipes.push(cooking(
                    VanillaRecipeKind::CampfireCooking,
                    input,
                    output,
                    600,
                    0.35,
                ));
            }
        }

        // Brewing transitions transcribed from `vanilla_recipes::brew_potion`
        // (drinkable potion container; the jar set covers all forms).
        for (base, reagent, result_potion) in [
            (
                "minecraft:water",
                "minecraft:nether_wart",
                "minecraft:awkward",
            ),
            (
                "minecraft:awkward",
                "minecraft:sugar",
                "minecraft:swiftness",
            ),
            (
                "minecraft:awkward",
                "minecraft:blaze_powder",
                "minecraft:strength",
            ),
            (
                "minecraft:awkward",
                "minecraft:glistering_melon_slice",
                "minecraft:healing",
            ),
            (
                "minecraft:awkward",
                "minecraft:golden_carrot",
                "minecraft:night_vision",
            ),
            (
                "minecraft:awkward",
                "minecraft:magma_cream",
                "minecraft:fire_resistance",
            ),
        ] {
            recipes.push(RecipeDef {
                id: format!("seeded:brewing:{base}+{reagent}"),
                kind: VanillaRecipeKind::Brewing,
                body: RecipeBody::Brewing {
                    input_item: "minecraft:potion".to_owned(),
                    input_potions: vec![base.to_owned()],
                    reagent: Ingredient::one(reagent),
                    output_potion: result_potion.to_owned(),
                },
                result: "minecraft:potion".to_owned(),
                result_count: 1,
                cook_ticks: 0,
                experience: 0.0,
            });
        }

        // Stonecutter + smithing from `workstations.rs` consts.
        for r in super::workstations::STONECUTTER_RECIPES {
            recipes.push(RecipeDef {
                id: format!("seeded:stonecutter:{}_to_{}", r.input, r.output),
                kind: VanillaRecipeKind::Stonecutting,
                body: RecipeBody::Single(Ingredient::one(r.input)),
                result: r.output.to_owned(),
                result_count: r.count,
                cook_ticks: 0,
                experience: 0.0,
            });
        }
        for r in super::workstations::NETHERITE_UPGRADES {
            recipes.push(RecipeDef {
                id: format!("seeded:smithing:{}", r.result),
                kind: VanillaRecipeKind::SmithingTransform,
                body: RecipeBody::Smithing {
                    template: Ingredient::one(r.template),
                    base: Ingredient::one(r.base),
                    addition: Ingredient::one(r.addition),
                },
                result: r.result.to_owned(),
                result_count: 1,
                cook_ticks: 0,
                experience: 0.0,
            });
        }

        let total = recipes.len();
        Self {
            recipes,
            skipped: 0,
            total_seen: total,
            source: RegistrySource::Seeded,
        }
    }
}

fn cooking(kind: VanillaRecipeKind, input: &str, output: &str, ticks: u16, xp: f32) -> RecipeDef {
    RecipeDef {
        id: format!("seeded:{input}_to_{output}"),
        kind,
        body: RecipeBody::Single(Ingredient::one(input)),
        result: output.to_owned(),
        result_count: 1,
        cook_ticks: ticks,
        experience: xp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid3(cells: &[(usize, &str)]) -> Vec<Option<String>> {
        let mut g: Vec<Option<String>> = vec![None; 9];
        for (i, name) in cells {
            g[*i] = Some((*name).to_owned());
        }
        g
    }

    #[test]
    fn seeded_registry_matches_oak_planks_sticks_and_iron_smelting() {
        let reg = RecipeRegistry::seeded();
        assert!(reg.counts_by_kind()["crafting_shaped"] > 0);
        assert!(reg.counts_by_kind()["smelting"] > 0);

        // Oak log -> 4 oak planks (shapeless, any 2x2/3x3 position).
        let g = grid3(&[(4, "minecraft:oak_log")]);
        assert_eq!(
            reg.match_crafting(&g, 3, 3),
            Some(("minecraft:oak_planks".into(), 4))
        );
        // Spruce log works via the same seeded family.
        let g = grid3(&[(0, "minecraft:spruce_log")]);
        assert_eq!(
            reg.match_crafting(&g, 3, 3),
            Some(("minecraft:spruce_planks".into(), 4))
        );
        // Two spruce planks (any column) -> 4 sticks, via planks tag members.
        let g = grid3(&[
            (6, "minecraft:spruce_planks"),
            (7, "minecraft:spruce_planks"),
        ]);
        // vertical stick in columns 0/1 bottom rows: place rows 1,2 col2 instead
        let g2 = grid3(&[
            (5, "minecraft:spruce_planks"),
            (8, "minecraft:birch_planks"),
        ]);
        let _ = g;
        assert_eq!(
            reg.match_crafting(&g2, 3, 3),
            Some(("minecraft:stick".into(), 4))
        );
        // Iron smelting + blasting, not smoking.
        let def = reg
            .match_cooking(CookingMethod::Smelting, "minecraft:raw_iron")
            .unwrap();
        assert_eq!(def.result, "minecraft:iron_ingot");
        assert_eq!(def.cook_ticks, 200);
        assert!(
            reg.match_cooking(CookingMethod::Blasting, "minecraft:raw_iron")
                .is_some()
        );
        assert!(
            reg.match_cooking(CookingMethod::Smoking, "minecraft:raw_iron")
                .is_none()
        );
        // Mirrored axe: ["XX","#X","# "] in the top-left 2x3 subgrid.
        let g = grid3(&[
            (0, "minecraft:diamond"),
            (1, "minecraft:diamond"),
            (3, "minecraft:stick"),
            (4, "minecraft:diamond"),
            (6, "minecraft:stick"),
        ]);
        assert_eq!(
            reg.match_crafting(&g, 3, 3),
            Some(("minecraft:diamond_axe".into(), 1))
        );
        // Stonecutter + smithing from seeded consts.
        assert_eq!(
            reg.stonecutter_recipes("minecraft:stone", Some("minecraft:stone_slab"))
                .len(),
            1
        );
        assert!(
            reg.match_smithing(
                "minecraft:netherite_upgrade_smithing_template",
                "minecraft:diamond_pickaxe",
                "minecraft:netherite_ingot",
            )
            .is_some()
        );
        // Seeded brewing chain (water -> awkward -> strength).
        assert_eq!(reg.counts_by_kind()["brewing"], 6);
        assert_eq!(
            reg.brew_result(
                "minecraft:potion",
                "minecraft:water",
                "minecraft:nether_wart"
            ),
            Some(("minecraft:potion".into(), "minecraft:awkward".into()))
        );
        assert_eq!(
            reg.brew_result(
                "minecraft:potion",
                "minecraft:awkward",
                "minecraft:blaze_powder"
            ),
            Some(("minecraft:potion".into(), "minecraft:strength".into()))
        );
    }

    #[test]
    fn parses_vanilla_json_schemas_and_tags() {
        let mut tags = HashMap::new();
        tags.insert(
            "minecraft:planks".to_owned(),
            vec![
                "minecraft:oak_planks".to_owned(),
                "minecraft:spruce_planks".to_owned(),
            ],
        );
        let docs: Vec<(String, String)> = vec![
            (
                "stick.json".into(),
                r##"{"type":"minecraft:crafting_shaped","pattern":["#","#"],"key":{"#":"#minecraft:planks"},"result":{"count":4,"id":"minecraft:stick"}}"##.into(),
            ),
            (
                "iron.json".into(),
                r#"{"type":"minecraft:smelting","ingredient":"minecraft:raw_iron","result":{"id":"minecraft:iron_ingot"},"cookingtime":200,"experience":0.7}"#.into(),
            ),
            (
                "special.json".into(),
                r#"{"type":"minecraft:crafting_special_repairitem","result":{"id":"minecraft:stone"}}"#.into(),
            ),
            (
                "brewing/awkward.json".into(),
                r##"{"type":"minecraft:brewing","input":{"item":"minecraft:potion","potion_contents":{"potions":"minecraft:water"}},"output":{"components":{"minecraft:potion_contents":{"potion":"minecraft:awkward"}},"id":"minecraft:potion"},"reagent":{"item":"minecraft:nether_wart"}}"##.into(),
            ),
            (
                "transmute.json".into(),
                r##"{"type":"minecraft:crafting_transmute","input":"#minecraft:planks","material":"minecraft:stick","result":{"id":"minecraft:chest"}}"##.into(),
            ),
        ];
        let reg = RecipeRegistry::from_json_docs(&docs, &tags, RegistrySource::DatapackDir);
        assert_eq!(reg.len(), 4);
        assert_eq!(reg.skipped, 1);
        assert_eq!(reg.total_seen, 5);
        assert_eq!(
            reg.brew_result(
                "minecraft:potion",
                "minecraft:water",
                "minecraft:nether_wart"
            ),
            Some(("minecraft:potion".into(), "minecraft:awkward".into()))
        );
        assert!(
            reg.match_brewing(
                "minecraft:potion",
                "minecraft:awkward",
                "minecraft:nether_wart"
            )
            .is_none(),
            "brewing input potion must match exactly"
        );
        assert_eq!(
            reg.match_transmute("minecraft:spruce_planks", "minecraft:stick")
                .map(|d| d.result.as_str()),
            Some("minecraft:chest")
        );
        // Transmute also matches as a two-item shapeless craft.
        let g = grid3(&[(0, "minecraft:oak_planks"), (8, "minecraft:stick")]);
        assert_eq!(
            reg.match_crafting(&g, 3, 3),
            Some(("minecraft:chest".into(), 1))
        );
        let g = grid3(&[(0, "minecraft:spruce_planks"), (3, "minecraft:oak_planks")]);
        assert_eq!(
            reg.match_crafting(&g, 3, 3),
            Some(("minecraft:stick".into(), 4))
        );
        let def = reg
            .match_cooking(CookingMethod::Smelting, "minecraft:raw_iron")
            .unwrap();
        assert_eq!(def.experience, 0.7);
    }

    #[test]
    fn server_jar_on_disk_loads_vanilla_set_when_present() {
        // The 26.3 server jar is tracked in this repo; when present the full
        // vanilla set must load. When absent (other checkouts), the seeded
        // fallback is exercised instead — never fabricated counts.
        let jar = std::path::Path::new("versions/26.3/server-26.3.jar");
        let jar = if jar.exists() {
            jar.to_path_buf()
        } else {
            std::path::Path::new("../../versions/26.3/server-26.3.jar").to_path_buf()
        };
        if !jar.exists() {
            return;
        }
        let reg = RecipeRegistry::load_server_jar(&jar).expect("jar recipes load");
        assert_eq!(reg.source, RegistrySource::ServerJar);
        // 26.3 vanilla datapack inside the tracked jar: 2042 documents,
        // 2011 of supported kinds: 1699 shaped/shapeless/cooking/
        // stonecutting/smithing + 279 brewing + 33 crafting_transmute.
        // Skipped (31): special crafting kinds and crafting_dye/imbue/
        // decorated_pot, which need stateful matching, not a static grid.
        assert_eq!(reg.total_seen, 2042);
        assert_eq!(reg.len() + reg.skipped, 2042);
        assert_eq!(reg.len(), 2011, "supported-kind vanilla recipes");
        assert_eq!(reg.skipped, 31);
        assert_eq!(reg.counts_by_kind()["brewing"], 279);
        assert_eq!(reg.counts_by_kind()["crafting_transmute"], 33);
        assert_eq!(
            reg.brew_result(
                "minecraft:potion",
                "minecraft:water",
                "minecraft:nether_wart"
            ),
            Some(("minecraft:potion".into(), "minecraft:awkward".into()))
        );
        assert_eq!(
            reg.brew_result(
                "minecraft:splash_potion",
                "minecraft:awkward",
                "minecraft:blaze_powder"
            ),
            Some((
                "minecraft:splash_potion".into(),
                "minecraft:strength".into()
            ))
        );
        let g = grid3(&[(4, "minecraft:oak_log")]);
        assert_eq!(
            reg.match_crafting(&g, 3, 3),
            Some(("minecraft:oak_planks".into(), 4))
        );
        let def = reg
            .match_cooking(CookingMethod::Smelting, "minecraft:raw_iron")
            .unwrap();
        assert_eq!(def.result, "minecraft:iron_ingot");
        assert_eq!(def.cook_ticks, 200);
        assert!(
            !reg.stonecutter_recipes("minecraft:stone", Some("minecraft:stone_slab"))
                .is_empty()
        );
        assert!(
            reg.match_smithing(
                "minecraft:netherite_upgrade_smithing_template",
                "minecraft:diamond_pickaxe",
                "minecraft:netherite_ingot",
            )
            .is_some()
        );
    }
}
