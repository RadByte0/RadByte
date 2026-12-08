//! Deterministic multi-chunk vanilla structures (`StructureStart` / `StructurePieces`).

use std::collections::BTreeMap;

use rad_core::registry_provider::RegistryProvider;

use super::datapack::VanillaDatapack;
use super::random::Xoroshiro128PlusPlus;
use crate::world::anvil::{ChunkColumn, MAX_WORLD_Y_MINUS_1, MIN_WORLD_Y};

#[derive(Debug, Clone, Copy)]
pub struct StructurePalette {
    pub cobblestone: u16,
    pub stone_bricks: u16,
    pub obsidian: u16,
    pub oak_planks: u16,
    pub sandstone: u16,
    pub end_portal_frame: u16,
}

impl StructurePalette {
    /// Builds the structure palette from the resolved worldgen palette.
    #[must_use]
    pub fn from_worldgen(pal: &crate::world::worldgen::WorldgenPalette) -> Self {
        Self {
            cobblestone: pal.cobblestone,
            stone_bricks: pal.stone_bricks,
            obsidian: pal.obsidian,
            oak_planks: pal.oak_planks,
            sandstone: pal.sandstone,
            end_portal_frame: pal.end_portal_frame,
        }
    }
}

impl Default for StructurePalette {
    fn default() -> Self {
        Self {
            cobblestone: 33,
            stone_bricks: 34,
            obsidian: 35,
            oak_planks: 36,
            sandstone: 37,
            end_portal_frame: 38,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureKind {
    RuinedPortal,
    Dungeon,
    Village,
    Mineshaft,
    DesertPyramid,
    JunglePyramid,
    PillagerOutpost,
    Stronghold,
}

/// Every [`StructureKind`] in the fixed order used for deterministic selection.
const STRUCTURE_KINDS: [StructureKind; 8] = [
    StructureKind::RuinedPortal,
    StructureKind::Dungeon,
    StructureKind::Village,
    StructureKind::Mineshaft,
    StructureKind::DesertPyramid,
    StructureKind::JunglePyramid,
    StructureKind::PillagerOutpost,
    StructureKind::Stronghold,
];

impl StructureKind {
    /// Substring matched against `structure/*.nbt` template keys for this kind.
    #[must_use]
    pub fn template_keyword(self) -> &'static str {
        match self {
            Self::RuinedPortal => "ruined_portal",
            Self::Dungeon => "dungeon",
            Self::Village => "village",
            Self::Mineshaft => "mineshaft",
            Self::DesertPyramid => "desert_pyramid",
            Self::JunglePyramid => "jungle_pyramid",
            Self::PillagerOutpost => "pillager_outpost",
            Self::Stronghold => "stronghold",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundingBox {
    pub min_x: i32,
    pub min_y: i32,
    pub min_z: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub max_z: i32,
}

#[derive(Debug, Clone)]
pub struct StructureStart {
    pub kind: StructureKind,
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub bounds: BoundingBox,
}

/// Mixes the world seed with region coordinates and a per-purpose salt.
fn region_seed(seed: i64, rx: i32, rz: i32, salt: u64) -> u64 {
    (seed as u64)
        .wrapping_add((rx as i64 as u64).wrapping_mul(34_187_312_871))
        .wrapping_add((rz as i64 as u64).wrapping_mul(132_897_987_541))
        .wrapping_add(salt)
}

#[must_use]
pub fn region_structure_chunk(
    seed: i64,
    rx: i32,
    rz: i32,
    spacing: i32,
    separation: i32,
    salt: u64,
) -> (i32, i32) {
    let mut rng = Xoroshiro128PlusPlus::from_seed(region_seed(seed, rx, rz, salt) as i64);
    let range = (spacing - separation).max(1) as u32;
    let cx = rx * spacing + rng.next_int_bounded(range) as i32;
    let cz = rz * spacing + rng.next_int_bounded(range) as i32;
    (cx, cz)
}

/// Salt used for the deterministic structure-kind draw (distinct from the
/// placement salt so kind selection never disturbs structure positions).
const STRUCTURE_KIND_SALT: u64 = 0x5354_5255_4354_0001;
/// Salt used to pick one template when several match the same kind.
const STRUCTURE_TEMPLATE_SALT: u64 = 0x5354_5255_4354_0002;
/// Salt used to draw the per-region template rotation and mirror.
const STRUCTURE_TRANSFORM_SALT: u64 = 0x5354_5255_4354_0003;

/// Deterministically chooses which [`StructureKind`] occupies region `(rx, rz)`.
fn structure_kind_at(seed: i64, rx: i32, rz: i32) -> StructureKind {
    let mut rng =
        Xoroshiro128PlusPlus::from_seed(region_seed(seed, rx, rz, STRUCTURE_KIND_SALT) as i64);
    STRUCTURE_KINDS[rng.next_int_bounded(STRUCTURE_KINDS.len() as u32) as usize]
}

/// Picks a template whose key contains the kind's keyword, deterministically
/// varying between matches by region.
fn template_for_kind(
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
    kind: StructureKind,
    seed: i64,
    rx: i32,
    rz: i32,
) -> Option<&ResolvedStructureTemplate> {
    let keyword = kind.template_keyword();
    let matches: Vec<&String> = templates
        .keys()
        .filter(|key| key.contains(keyword))
        .collect();
    if matches.is_empty() {
        return None;
    }
    let index =
        (region_seed(seed, rx, rz, STRUCTURE_TEMPLATE_SALT) % matches.len() as u64) as usize;
    templates.get(matches[index])
}

/// Deterministically chooses the template rotation and mirror for region `(rx, rz)`.
///
/// Uses its own salt so adding transforms never disturbs structure positions,
/// kinds, or template choices.
fn structure_transform_at(seed: i64, rx: i32, rz: i32) -> (Rotation, Mirror) {
    let mut rng =
        Xoroshiro128PlusPlus::from_seed(region_seed(seed, rx, rz, STRUCTURE_TRANSFORM_SALT) as i64);
    let rotation = Rotation::ALL[rng.next_int_bounded(Rotation::ALL.len() as u32) as usize];
    let mirror = Mirror::ALL[rng.next_int_bounded(Mirror::ALL.len() as u32) as usize];
    (rotation, mirror)
}

#[must_use]
pub fn stronghold_chunks(seed: i64) -> Vec<(i32, i32)> {
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
    let mut out = Vec::with_capacity(128);
    let ring_counts = [3, 6, 10, 15, 21, 28, 36, 9];
    for (ring_idx, &count) in ring_counts.iter().enumerate() {
        let base_dist = 1408.0 + (ring_idx as f64) * 1536.0;
        let mut angle = rng.next_double() * std::f64::consts::TAU;
        for _ in 0..count {
            let dist = base_dist + (rng.next_double() - 0.5) * 256.0;
            let cx = ((dist * angle.cos()) / 16.0).round() as i32;
            let cz = ((dist * angle.sin()) / 16.0).round() as i32;
            out.push((cx, cz));
            angle += std::f64::consts::TAU / f64::from(count);
        }
    }
    out
}

fn fill_clipped(
    col: &mut ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
    bounds: BoundingBox,
    block: u16,
) {
    let min_wx = chunk_x * 16;
    let max_wx = min_wx + 15;
    let min_wz = chunk_z * 16;
    let max_wz = min_wz + 15;

    let x0 = bounds.min_x.max(min_wx);
    let x1 = bounds.max_x.min(max_wx);
    let z0 = bounds.min_z.max(min_wz);
    let z1 = bounds.max_z.min(max_wz);
    let y0 = bounds.min_y.max(MIN_WORLD_Y);
    let y1 = bounds.max_y.min(MAX_WORLD_Y_MINUS_1);

    for wx in x0..=x1 {
        for wz in z0..=z1 {
            for wy in y0..=y1 {
                col.set_block((wx - min_wx) as usize, wy, (wz - min_wz) as usize, block);
            }
        }
    }
}

/// A structure template whose palette entries have been resolved to block state IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedStructureTemplate {
    /// Template size `[x, y, z]` in blocks.
    pub size: [i32; 3],
    /// Blocks as `([x, y, z], state)` relative to the template origin.
    pub blocks: Vec<([i32; 3], u16)>,
}

/// Resolves every `structure/*.nbt` template in `pack` to block state IDs using `provider`.
///
/// Palette entries are looked up by name through [`RegistryProvider::block_by_name`];
/// NBT `Properties` are applied with [`RegistryProvider::state_with_properties`],
/// falling back to the block's default state when a property is not recognised.
/// Palette entries that cannot be resolved are skipped together with the blocks
/// that reference them. The result is ordered by template key.
#[must_use]
pub fn resolve_structure_templates(
    pack: &VanillaDatapack,
    provider: &dyn RegistryProvider,
) -> BTreeMap<String, ResolvedStructureTemplate> {
    let mut resolved = BTreeMap::new();
    for (key, template) in &pack.structures {
        let palette: Vec<Option<u16>> = template
            .palette
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let entry = provider.block_by_name(name)?;
                let properties: Vec<(&str, &str)> = template
                    .palette_properties
                    .get(index)
                    .map(|props| {
                        props
                            .iter()
                            .map(|(name, value)| (name.as_str(), value.as_str()))
                            .collect()
                    })
                    .unwrap_or_default();
                if properties.is_empty() {
                    Some(entry.default_state)
                } else {
                    Some(
                        provider
                            .state_with_properties(entry.default_state, &properties)
                            .unwrap_or(entry.default_state),
                    )
                }
            })
            .collect();
        let blocks = template
            .blocks
            .iter()
            .filter_map(|&(pos, palette_index)| {
                Some((pos, palette.get(palette_index).copied().flatten()?))
            })
            .collect();
        resolved.insert(
            key.clone(),
            ResolvedStructureTemplate {
                size: template.size,
                blocks,
            },
        );
    }
    resolved
}

/// Rotation around the vertical axis applied to a structure template.
///
/// Rotations act on template-local offsets `(x, y, z)` where `x` grows east
/// and `z` grows south, and re-normalize the result into the rotated bounding
/// box so blocks stay inside `0..rotated_size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    /// No rotation.
    None,
    /// A quarter turn clockwise when seen from above.
    Clockwise90,
    /// A half turn.
    Clockwise180,
    /// A quarter turn counter-clockwise when seen from above.
    CounterClockwise90,
}

impl Rotation {
    /// Every rotation in quarter-turn order.
    pub const ALL: [Self; 4] = [
        Self::None,
        Self::Clockwise90,
        Self::Clockwise180,
        Self::CounterClockwise90,
    ];

    /// Bounding-box size after this rotation; quarter turns swap the X and Z extents.
    #[must_use]
    pub fn rotated_size(self, size: [i32; 3]) -> [i32; 3] {
        match self {
            Self::None | Self::Clockwise180 => size,
            Self::Clockwise90 | Self::CounterClockwise90 => [size[2], size[1], size[0]],
        }
    }

    /// Rotates `offset` around the template origin using the original `size`.
    ///
    /// The result lies in `0..self.rotated_size(size)`.
    #[must_use]
    pub fn apply(self, offset: [i32; 3], size: [i32; 3]) -> [i32; 3] {
        let [x, y, z] = offset;
        let [sx, _, sz] = size;
        match self {
            Self::None => [x, y, z],
            // (x, z) -> (-z, x), re-normalized into 0..sz by adding sz - 1 to x.
            Self::Clockwise90 => [sz - 1 - z, y, x],
            Self::Clockwise180 => [sx - 1 - x, y, sz - 1 - z],
            // (x, z) -> (z, -x), re-normalized into 0..sx by adding sx - 1 to z.
            Self::CounterClockwise90 => [z, y, sx - 1 - x],
        }
    }
}

/// Mirror axis applied to a structure template before rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mirror {
    /// No mirroring.
    None,
    /// Flips the X axis (east/west).
    LeftRight,
    /// Flips the Z axis (north/south).
    FrontBack,
}

impl Mirror {
    /// Every mirror in draw order.
    pub const ALL: [Self; 3] = [Self::None, Self::LeftRight, Self::FrontBack];

    /// Mirrors `offset` inside the original template `size`.
    #[must_use]
    pub fn apply(self, offset: [i32; 3], size: [i32; 3]) -> [i32; 3] {
        let [x, y, z] = offset;
        match self {
            Self::None => [x, y, z],
            Self::LeftRight => [size[0] - 1 - x, y, z],
            Self::FrontBack => [x, y, size[2] - 1 - z],
        }
    }
}

/// Applies `mirror` first, then `rotation`, to a template block offset.
///
/// `size` is the original template size. The returned offset lies inside
/// [`Rotation::rotated_size`] of the rotated template.
#[must_use]
pub fn transform_template_offset(
    offset: [i32; 3],
    size: [i32; 3],
    rotation: Rotation,
    mirror: Mirror,
) -> [i32; 3] {
    rotation.apply(mirror.apply(offset, size), size)
}

/// Places `template` with its origin at world `(origin[0], origin[1], origin[2])`.
///
/// `rotation` and `mirror` transform every block offset first; blocks outside
/// chunk `(chunk_x, chunk_z)` or outside the valid world height range are
/// ignored afterwards.
fn place_template_clipped(
    col: &mut ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
    origin: [i32; 3],
    template: &ResolvedStructureTemplate,
    rotation: Rotation,
    mirror: Mirror,
) {
    let min_wx = chunk_x * 16;
    let max_wx = min_wx + 15;
    let min_wz = chunk_z * 16;
    let max_wz = min_wz + 15;
    for &([dx, dy, dz], state) in &template.blocks {
        let [dx, dy, dz] = transform_template_offset([dx, dy, dz], template.size, rotation, mirror);
        let wx = origin[0].saturating_add(dx);
        let wy = origin[1].saturating_add(dy);
        let wz = origin[2].saturating_add(dz);
        if wx < min_wx || wx > max_wx || wz < min_wz || wz > max_wz {
            continue;
        }
        if !(MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&wy) {
            continue;
        }
        col.set_block((wx - min_wx) as usize, wy, (wz - min_wz) as usize, state);
    }
}

/// Y coordinate used as the origin when no terrain height is available.
///
/// Vanilla structures follow terrain height maps; the generator passes its
/// per-column surface heights to [`place_structures_in_chunk_with_templates`],
/// while the legacy [`place_structures_in_chunk`] wrapper anchors templates at
/// `y = 64` (the same origin as the legacy obsidian placeholder box).
pub const STRUCTURE_TEMPLATE_ORIGIN_Y: i32 = 64;

/// Terrain surface Y at the structure origin column `(wx, wz)`.
///
/// `surface_ys` holds this chunk's column heights indexed by `lx * 16 + lz`.
/// An origin outside the chunk (structures may start in a neighbouring chunk)
/// uses the nearest in-chunk column. The result is clamped to the world bounds.
fn structure_origin_y(
    surface_ys: &[i32; 256],
    chunk_x: i32,
    chunk_z: i32,
    wx: i32,
    wz: i32,
) -> i32 {
    let lx = (wx - chunk_x * 16).clamp(0, 15) as usize;
    let lz = (wz - chunk_z * 16).clamp(0, 15) as usize;
    surface_ys[lx * 16 + lz].clamp(MIN_WORLD_Y, MAX_WORLD_Y_MINUS_1)
}

/// Places structures in chunk `(cx, cz)`, using datapack templates when available.
///
/// Each deterministic structure position gets a [`StructureKind`] draw, and the
/// matching template (a key containing [`StructureKind::template_keyword`]) is
/// placed with its base on the terrain surface at the structure origin column
/// (`surface_ys`, indexed by `lx * 16 + lz`), clipped to this chunk and the
/// world bounds. Every region's template is also rotated and mirrored
/// deterministically from the region seed. When no template matches the kind,
/// the legacy `5x5x5` obsidian placeholder box is placed at `y = 64` instead.
pub fn place_structures_in_chunk_with_templates(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    surface_ys: &[i32; 256],
    palette: &StructurePalette,
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
) {
    let spacing = 16;
    let rx = cx.div_euclid(spacing);
    let rz = cz.div_euclid(spacing);
    for drx in -1..=1 {
        for drz in -1..=1 {
            let (scx, scz) = region_structure_chunk(seed, rx + drx, rz + drz, spacing, 6, 10387312);
            let wx = scx * 16 + 8;
            let wz = scz * 16 + 8;
            let kind = structure_kind_at(seed, rx + drx, rz + drz);
            if let Some(template) = template_for_kind(templates, kind, seed, rx + drx, rz + drz) {
                let (rotation, mirror) = structure_transform_at(seed, rx + drx, rz + drz);
                let origin_y = structure_origin_y(surface_ys, cx, cz, wx, wz);
                place_template_clipped(col, cx, cz, [wx, origin_y, wz], template, rotation, mirror);
                continue;
            }
            let portal_box = BoundingBox {
                min_x: wx - 2,
                min_y: 64,
                min_z: wz - 2,
                max_x: wx + 2,
                max_y: 68,
                max_z: wz + 2,
            };
            fill_clipped(col, cx, cz, portal_box, palette.obsidian);
        }
    }
}

/// Places structures in chunk `(cx, cz)` using the legacy obsidian placeholder boxes.
pub fn place_structures_in_chunk(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    palette: &StructurePalette,
) {
    let surface_ys = [STRUCTURE_TEMPLATE_ORIGIN_Y; 256];
    place_structures_in_chunk_with_templates(
        seed,
        cx,
        cz,
        col,
        &surface_ys,
        palette,
        &BTreeMap::new(),
    );
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rad_core::registry_provider::{
        BlockRegistryEntry, RegistryProvider, RegistryProviderError, RegistryTagSet, TagDefinition,
        VersionMetadata,
    };

    use super::*;
    use crate::registries::{Version26_3Registries, synthetic_26_3_test_provider};
    use crate::world::vanilla::datapack::StructureTemplate;

    #[test]
    fn template_placement_clips_to_chunk_and_world_bounds() {
        let mut col = ChunkColumn::flat();
        let template = ResolvedStructureTemplate {
            size: [32, 384, 32],
            blocks: vec![
                ([0, 0, 0], 100),
                ([7, 0, 7], 101),
                ([-9, 0, 0], 102),
                ([8, 0, 0], 103),
                ([0, 0, -9], 104),
                ([0, 0, 8], 105),
                ([0, MIN_WORLD_Y - 64 - 1, 0], 106),
                ([0, MAX_WORLD_Y_MINUS_1 - 64 + 1, 0], 107),
                ([0, MIN_WORLD_Y - 64, 0], 108),
                ([0, MAX_WORLD_Y_MINUS_1 - 64, 0], 109),
            ],
        };
        place_template_clipped(
            &mut col,
            0,
            0,
            [8, 64, 8],
            &template,
            Rotation::None,
            Mirror::None,
        );
        // Blocks inside the chunk are placed.
        assert_eq!(col.get_block(8, 64, 8), 100);
        assert_eq!(col.get_block(15, 64, 15), 101);
        // Blocks one past the chunk edges are ignored.
        assert_eq!(col.get_block(0, 64, 8), 0);
        assert_eq!(col.get_block(8, 64, 0), 0);
        // Exactly on the world Y limits is placed; one past the limits is ignored.
        assert_eq!(col.get_block(8, MIN_WORLD_Y, 8), 108);
        assert_eq!(col.get_block(8, MAX_WORLD_Y_MINUS_1, 8), 109);
    }

    #[test]
    fn quarter_turns_swap_x_and_z_extents() {
        assert_eq!(Rotation::None.rotated_size([3, 2, 5]), [3, 2, 5]);
        assert_eq!(Rotation::Clockwise90.rotated_size([3, 2, 5]), [5, 2, 3]);
        assert_eq!(Rotation::Clockwise180.rotated_size([3, 2, 5]), [3, 2, 5]);
        assert_eq!(
            Rotation::CounterClockwise90.rotated_size([3, 2, 5]),
            [5, 2, 3]
        );
    }

    #[test]
    fn rotation_and_mirror_transform_asymmetric_blocks() {
        let size = [2, 1, 2];
        let blocks = [[0, 0, 0], [1, 0, 0], [0, 0, 1]];
        let rotated = |rotation: Rotation| {
            blocks
                .iter()
                .map(|&pos| rotation.apply(pos, size))
                .collect::<Vec<_>>()
        };

        assert_eq!(
            rotated(Rotation::None),
            vec![[0, 0, 0], [1, 0, 0], [0, 0, 1]]
        );
        // Clockwise quarter turn: (x, z) -> (sz - 1 - z, x).
        assert_eq!(
            rotated(Rotation::Clockwise90),
            vec![[1, 0, 0], [1, 0, 1], [0, 0, 0]]
        );
        assert_eq!(
            rotated(Rotation::Clockwise180),
            vec![[1, 0, 1], [0, 0, 1], [1, 0, 0]]
        );
        // Counter-clockwise quarter turn: (x, z) -> (z, sx - 1 - x).
        assert_eq!(
            rotated(Rotation::CounterClockwise90),
            vec![[0, 0, 1], [0, 0, 0], [1, 0, 1]]
        );

        let mirrored = |mirror: Mirror| {
            blocks
                .iter()
                .map(|&pos| mirror.apply(pos, size))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            mirrored(Mirror::None),
            vec![[0, 0, 0], [1, 0, 0], [0, 0, 1]]
        );
        assert_eq!(
            mirrored(Mirror::LeftRight),
            vec![[1, 0, 0], [0, 0, 0], [1, 0, 1]]
        );
        assert_eq!(
            mirrored(Mirror::FrontBack),
            vec![[0, 0, 1], [1, 0, 1], [0, 0, 0]]
        );

        // Mirror is applied before rotation.
        assert_eq!(
            transform_template_offset([0, 0, 0], size, Rotation::Clockwise90, Mirror::LeftRight),
            [1, 0, 1]
        );

        // Every combination stays inside the rotated bounds and remains a bijection.
        let full_size = [3, 1, 2];
        for rotation in Rotation::ALL {
            let rotated_size = rotation.rotated_size(full_size);
            for mirror in Mirror::ALL {
                let mut seen = std::collections::BTreeSet::new();
                for x in 0..full_size[0] {
                    for z in 0..full_size[2] {
                        let pos = transform_template_offset([x, 0, z], full_size, rotation, mirror);
                        assert!(
                            (0..rotated_size[0]).contains(&pos[0])
                                && (0..rotated_size[2]).contains(&pos[2]),
                            "{rotation:?}/{mirror:?} produced {pos:?} outside {rotated_size:?}"
                        );
                        assert!(
                            seen.insert(pos),
                            "{rotation:?}/{mirror:?} is not a bijection"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn clipping_is_applied_after_rotation() {
        let template = ResolvedStructureTemplate {
            size: [1, 1, 4],
            blocks: vec![([0, 0, 0], 200)],
        };
        // A clockwise quarter turn moves the block to x = sz - 1 = 3.
        let mut inside = ChunkColumn::flat();
        place_template_clipped(
            &mut inside,
            0,
            0,
            [12, 70, 5],
            &template,
            Rotation::Clockwise90,
            Mirror::None,
        );
        assert_eq!(inside.get_block(15, 70, 5), 200);

        let mut clipped = ChunkColumn::flat();
        place_template_clipped(
            &mut clipped,
            0,
            0,
            [15, 70, 5],
            &template,
            Rotation::Clockwise90,
            Mirror::None,
        );
        assert_eq!(
            clipped.get_block(15, 70, 5),
            0,
            "rotated block past the chunk edge must be dropped"
        );
    }

    #[test]
    fn template_selection_matches_kind_keywords() {
        let template = ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], 1)],
        };
        let templates = BTreeMap::from([
            ("desert_pyramid".to_owned(), template.clone()),
            ("ruined_portal/portal_1".to_owned(), template.clone()),
            ("village/plains/house".to_owned(), template),
        ]);
        assert!(template_for_kind(&templates, StructureKind::RuinedPortal, 1, 0, 0).is_some());
        assert!(template_for_kind(&templates, StructureKind::Village, 1, 0, 0).is_some());
        assert!(template_for_kind(&templates, StructureKind::DesertPyramid, 1, 0, 0).is_some());
        assert!(template_for_kind(&templates, StructureKind::Dungeon, 1, 0, 0).is_none());
    }

    #[test]
    fn empty_template_map_preserves_legacy_obsidian_boxes() {
        let palette = StructurePalette::default();
        let mut legacy = ChunkColumn::flat();
        place_structures_in_chunk(7, 0, 0, &mut legacy, &palette);
        let mut wrapped = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            7,
            0,
            0,
            &mut wrapped,
            &[STRUCTURE_TEMPLATE_ORIGIN_Y; 256],
            &palette,
            &BTreeMap::new(),
        );
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_eq!(
                        legacy.get_block(x, y, z),
                        wrapped.get_block(x, y, z),
                        "columns differ at ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    #[test]
    fn templates_are_placed_on_the_terrain_surface() {
        let palette = StructurePalette::default();
        let state = 77;
        let template = ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], state)],
        };
        let mut templates = BTreeMap::new();
        for kind in STRUCTURE_KINDS {
            templates.insert(
                format!("{}/test", kind.template_keyword()),
                template.clone(),
            );
        }
        // Find a seed whose structure origin for region (0, 0) lies inside chunk (0, 0).
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 16, 6, 10387312) == (0, 0))
            .expect("a seed with a structure origin inside chunk (0, 0)");
        let mut surface_ys = [MIN_WORLD_Y; 256];
        surface_ys[8 * 16 + 8] = 70;
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &surface_ys,
            &palette,
            &templates,
        );
        assert_eq!(col.get_block(8, 70, 8), state);
        assert_eq!(col.get_block(8, STRUCTURE_TEMPLATE_ORIGIN_Y, 8), 0);
        assert_ne!(col.get_block(8, 70, 8), palette.obsidian);

        // Heights beyond the world bounds are clamped into the buildable range.
        let mut clamped_ys = [MIN_WORLD_Y; 256];
        clamped_ys[8 * 16 + 8] = MAX_WORLD_Y_MINUS_1 + 50;
        let mut clamped = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut clamped,
            &clamped_ys,
            &palette,
            &templates,
        );
        assert_eq!(clamped.get_block(8, MAX_WORLD_Y_MINUS_1, 8), state);
    }

    /// Synthetic provider extended with one property-carrying block.
    struct PropertyProvider {
        base: crate::registries::Synthetic26_3TestProvider,
    }

    fn prop_block_entry() -> BlockRegistryEntry {
        BlockRegistryEntry {
            block_id: 500,
            name: "test:prop_block".to_owned(),
            default_state: 100,
            min_state: 100,
            max_state: 103,
        }
    }

    impl RegistryProvider for PropertyProvider {
        fn metadata(&self) -> VersionMetadata {
            self.base.metadata()
        }

        fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
            if name == "test:prop_block" {
                return Some(prop_block_entry());
            }
            self.base.block_by_name(name)
        }

        fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
            if (100..=103).contains(&state) {
                return Some(prop_block_entry());
            }
            self.base.block_by_state(state)
        }

        fn state_with_properties(&self, state: u16, properties: &[(&str, &str)]) -> Option<u16> {
            if (100..=103).contains(&state)
                && properties.len() == 1
                && properties[0] == ("facing", "north")
            {
                return Some(102);
            }
            None
        }

        fn item_by_name(&self, name: &str) -> Option<i32> {
            self.base.item_by_name(name)
        }

        fn item_name_by_id(&self, id: i32) -> Option<&str> {
            self.base.item_name_by_id(id)
        }

        fn entity_by_name(&self, name: &str) -> Option<i32> {
            self.base.entity_by_name(name)
        }

        fn menu_by_name(&self, name: &str) -> Option<i32> {
            self.base.menu_by_name(name)
        }

        fn block_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            self.base.block_tags()
        }

        fn item_tags(&self) -> Result<Vec<TagDefinition>, RegistryProviderError> {
            self.base.item_tags()
        }

        fn core_registry_tags(&self) -> Result<Vec<RegistryTagSet>, RegistryProviderError> {
            self.base.core_registry_tags()
        }
    }

    #[test]
    fn resolve_structure_templates_applies_palette_properties() {
        let base = synthetic_26_3_test_provider();
        let planks_state = base
            .block_by_name("minecraft:oak_planks")
            .expect("synthetic oak planks")
            .default_state;
        let regs = Version26_3Registries::from_provider(Arc::new(PropertyProvider { base }), true)
            .expect("synthetic registries resolve");

        let mut pack = VanillaDatapack::fallback();
        pack.structures.insert(
            "test:props".to_owned(),
            StructureTemplate {
                size: [4, 1, 1],
                palette: vec![
                    "minecraft:oak_planks".to_owned(),
                    "test:unknown".to_owned(),
                    "test:prop_block".to_owned(),
                    "test:prop_block".to_owned(),
                ],
                palette_properties: vec![
                    BTreeMap::new(),
                    BTreeMap::new(),
                    BTreeMap::from([("facing".to_owned(), "north".to_owned())]),
                    BTreeMap::from([("facing".to_owned(), "south".to_owned())]),
                ],
                blocks: vec![
                    ([0, 0, 0], 0),
                    ([1, 0, 0], 1),
                    ([2, 0, 0], 2),
                    ([3, 0, 0], 3),
                    ([4, 0, 0], 7),
                ],
            },
        );

        let resolved = resolve_structure_templates(&pack, regs.provider().as_ref());
        let template = resolved.get("test:props").expect("resolved template");
        assert_eq!(template.size, [4, 1, 1]);
        assert_eq!(
            template.blocks,
            vec![
                ([0, 0, 0], planks_state),
                // Property applied through the provider.
                ([2, 0, 0], 102),
                // Unknown property value falls back to the default state.
                ([3, 0, 0], 100),
            ]
        );
    }
}
