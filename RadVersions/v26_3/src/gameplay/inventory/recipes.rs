//! Data-pack JSON crafting recipe loader and matcher.

use std::io::Read;

use super::{SimpleSlot, is_empty};

/// Maximum size of a single recipe JSON file read into memory.
const MAX_RECIPE_FILE_BYTES: u64 = 64 * 1024;
/// Maximum number of custom recipes loaded from one data pack directory.
const MAX_CUSTOM_RECIPES: usize = 4096;

/// Data-pack JSON recipe definition loaded from `<world_dir>/datapacks/recipes/*.json`.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DataPackRecipe {
    /// Human-readable recipe identifier.
    pub id: String,
    /// Required item IDs in the 3x3 grid (`0` = empty slot).
    pub ingredients: [i32; 9],
    /// Output item ID.
    pub result_item_id: i32,
    /// Output stack count.
    pub result_count: i32,
}

/// Loads all valid JSON recipe files from `<world_dir>/datapacks/recipes/`.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn load_custom_recipes_from_dir(world_dir: &std::path::Path) -> Vec<DataPackRecipe> {
    let dir = world_dir.join("datapacks").join("recipes");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut recipes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if recipes.len() >= MAX_CUSTOM_RECIPES {
            tracing::warn!(
                cap = MAX_CUSTOM_RECIPES,
                "custom recipe cap reached; ignoring the remaining recipe files"
            );
            break;
        }
        // Cap + 1 so an oversized file is detected without trusting (or
        // materializing) its full contents.
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let mut raw_bytes = Vec::new();
        if file
            .take(MAX_RECIPE_FILE_BYTES + 1)
            .read_to_end(&mut raw_bytes)
            .is_err()
        {
            continue;
        }
        if raw_bytes.len() as u64 > MAX_RECIPE_FILE_BYTES {
            tracing::warn!(
                path = %path.display(),
                cap = MAX_RECIPE_FILE_BYTES,
                "recipe file exceeds the size cap; skipping"
            );
            continue;
        }
        let Ok(raw) = String::from_utf8(raw_bytes) else {
            continue;
        };
        if let Ok(recipe) = serde_json::from_str::<DataPackRecipe>(&raw)
            && recipe.result_item_id > 0
            && recipe.result_count > 0
        {
            recipes.push(recipe);
        }
    }
    recipes
}

/// Matches a 3x3 crafting grid against loaded data-pack recipes.
#[cfg_attr(not(test), allow(dead_code))]
#[must_use]
pub fn match_custom_recipe(grid: &[SimpleSlot; 9], recipes: &[DataPackRecipe]) -> SimpleSlot {
    for recipe in recipes {
        let matches = grid
            .iter()
            .zip(recipe.ingredients.iter())
            .all(|(slot, &req)| {
                if req == 0 {
                    is_empty(*slot)
                } else {
                    !is_empty(*slot) && slot.item_id == req
                }
            });
        if matches {
            return SimpleSlot {
                count: recipe.result_count,
                item_id: recipe.result_item_id,
            };
        }
    }
    SimpleSlot::default()
}
