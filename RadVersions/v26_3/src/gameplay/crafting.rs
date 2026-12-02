//! 2x2 and 3x3 shaped and shapeless crafting recipe matching.

/// A 2x2 or 3x3 crafting grid holding optional item identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CraftingGrid {
    /// Grid side length (`2` or `3`).
    pub size: usize,
    /// Row-major slots (`size * size`).
    pub slots: Vec<Option<&'static str>>,
}

impl CraftingGrid {
    /// Creates an empty `size x size` crafting grid.
    #[must_use]
    pub fn new(size: usize) -> Self {
        Self {
            size,
            slots: vec![None; size * size],
        }
    }
}

/// Shaped crafting recipe with a `width x height` pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapedRecipe {
    /// Pattern width (`1..=3`).
    pub width: usize,
    /// Pattern height (`1..=3`).
    pub height: usize,
    /// Row-major required items (`width * height`).
    pub pattern: &'static [Option<&'static str>],
    /// Output item identifier.
    pub output: &'static str,
    /// Output stack count.
    pub count: u8,
}

/// Shapeless crafting recipe requiring an unordered multiset of ingredients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapelessRecipe {
    /// Required ingredient identifiers.
    pub ingredients: &'static [&'static str],
    /// Output item identifier.
    pub output: &'static str,
    /// Output stack count.
    pub count: u8,
}

/// Matches a shaped recipe anywhere inside `grid` (trimmed to its bounding box).
#[must_use]
pub fn match_shaped(grid: &CraftingGrid, recipe: &ShapedRecipe) -> Option<(&'static str, u8)> {
    if recipe.width > grid.size || recipe.height > grid.size {
        return None;
    }
    for oy in 0..=(grid.size - recipe.height) {
        for ox in 0..=(grid.size - recipe.width) {
            let mut ok = true;
            for gy in 0..grid.size {
                for gx in 0..grid.size {
                    let in_box =
                        gy >= oy && gy < oy + recipe.height && gx >= ox && gx < ox + recipe.width;
                    let expected = if in_box {
                        recipe.pattern[(gy - oy) * recipe.width + (gx - ox)]
                    } else {
                        None
                    };
                    if grid.slots[gy * grid.size + gx] != expected {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
            }
            if ok {
                return Some((recipe.output, recipe.count));
            }
        }
    }
    None
}

/// Matches a shapeless recipe against all non-empty slots in `grid`.
#[must_use]
pub fn match_shapeless(
    grid: &CraftingGrid,
    recipe: &ShapelessRecipe,
) -> Option<(&'static str, u8)> {
    let mut present: Vec<&'static str> = grid.slots.iter().flatten().copied().collect();
    if present.len() != recipe.ingredients.len() {
        return None;
    }
    let mut expected: Vec<&'static str> = recipe.ingredients.to_vec();
    present.sort_unstable();
    expected.sort_unstable();
    (present == expected).then_some((recipe.output, recipe.count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaped_2x2_sticks_and_3x3_crafting_table_match() {
        let sticks = ShapedRecipe {
            width: 1,
            height: 2,
            pattern: &[Some("oak_planks"), Some("oak_planks")],
            output: "stick",
            count: 4,
        };
        let mut grid2 = CraftingGrid::new(2);
        grid2.slots[1] = Some("oak_planks");
        grid2.slots[3] = Some("oak_planks");
        assert_eq!(match_shaped(&grid2, &sticks), Some(("stick", 4)));

        let table = ShapedRecipe {
            width: 2,
            height: 2,
            pattern: &[
                Some("oak_planks"),
                Some("oak_planks"),
                Some("oak_planks"),
                Some("oak_planks"),
            ],
            output: "crafting_table",
            count: 1,
        };
        let mut grid3 = CraftingGrid::new(3);
        grid3.slots[4] = Some("oak_planks");
        grid3.slots[5] = Some("oak_planks");
        grid3.slots[7] = Some("oak_planks");
        grid3.slots[8] = Some("oak_planks");
        assert_eq!(match_shaped(&grid3, &table), Some(("crafting_table", 1)));
    }

    #[test]
    fn shapeless_planks_recipe_matches_in_any_slot() {
        let planks = ShapelessRecipe {
            ingredients: &["oak_log"],
            output: "oak_planks",
            count: 4,
        };
        let mut grid = CraftingGrid::new(2);
        grid.slots[3] = Some("oak_log");
        assert_eq!(match_shapeless(&grid, &planks), Some(("oak_planks", 4)));
    }
}
