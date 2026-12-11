//! Deterministic multi-chunk vanilla structures (`StructureStart` / `StructurePieces`).

use std::collections::BTreeMap;

use rad_core::registry_provider::RegistryProvider;

use super::datapack::VanillaDatapack;
use super::random::Xoroshiro128PlusPlus;
use crate::world::anvil::{ChunkColumn, MAX_WORLD_Y_MINUS_1, MIN_WORLD_Y};

#[derive(Debug, Clone, Copy)]
pub struct StructurePalette {
    pub air: u16,
    pub cobblestone: u16,
    pub stone_bricks: u16,
    pub obsidian: u16,
    pub oak_planks: u16,
    pub sandstone: u16,
    pub end_portal_frame: u16,
    pub sand: u16,
    pub chiseled_sandstone: u16,
    pub dark_oak_planks: u16,
    pub dark_oak_log: u16,
    pub oak_log: u16,
    pub snow_block: u16,
    pub packed_ice: u16,
    pub chest: u16,
    pub tnt: u16,
    pub mossy_cobblestone: u16,
    pub bedrock: u16,
    pub lava: u16,
    pub prismarine: u16,
    pub prismarine_bricks: u16,
    pub dark_prismarine: u16,
    pub sea_lantern: u16,
}

impl StructurePalette {
    /// Builds the structure palette from the resolved worldgen palette.
    #[must_use]
    pub fn from_worldgen(pal: &crate::world::worldgen::WorldgenPalette) -> Self {
        Self {
            air: pal.air,
            cobblestone: pal.cobblestone,
            stone_bricks: pal.stone_bricks,
            obsidian: pal.obsidian,
            oak_planks: pal.oak_planks,
            sandstone: pal.sandstone,
            end_portal_frame: pal.end_portal_frame,
            sand: pal.sand,
            chiseled_sandstone: pal.chiseled_sandstone,
            dark_oak_planks: pal.dark_oak_planks,
            dark_oak_log: pal.dark_oak_log,
            oak_log: pal.oak_log,
            snow_block: pal.snow_block,
            packed_ice: pal.packed_ice,
            chest: pal.chest,
            tnt: pal.tnt,
            mossy_cobblestone: pal.mossy_cobblestone,
            bedrock: pal.bedrock,
            lava: pal.lava,
            prismarine: pal.prismarine,
            prismarine_bricks: pal.prismarine_bricks,
            dark_prismarine: pal.dark_prismarine,
            sea_lantern: pal.sea_lantern,
        }
    }
}

impl Default for StructurePalette {
    fn default() -> Self {
        Self {
            air: 0,
            cobblestone: 33,
            stone_bricks: 34,
            obsidian: 35,
            oak_planks: 36,
            sandstone: 37,
            end_portal_frame: 38,
            sand: 39,
            chiseled_sandstone: 40,
            dark_oak_planks: 41,
            dark_oak_log: 42,
            oak_log: 43,
            snow_block: 44,
            packed_ice: 45,
            chest: 46,
            tnt: 47,
            mossy_cobblestone: 48,
            bedrock: 49,
            lava: 50,
            prismarine: 51,
            prismarine_bricks: 52,
            dark_prismarine: 53,
            sea_lantern: 54,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureKind {
    RuinedPortal,
    Village,
    Mineshaft,
    DesertPyramid,
    JunglePyramid,
    PillagerOutpost,
    Stronghold,
    Shipwreck,
    OceanRuin,
    AbandonedCamp,
    Igloo,
    SwampHut,
    BuriedTreasure,
    OceanMonument,
}

/// Structures that have a whole-structure (or single-building) template in
/// the datapack and can be stamped today, each with its vanilla
/// `structure_set` grid (`spacing`/`separation` in chunks, `salt`).
///
/// Procedural kinds (pyramids, mineshafts, strongholds) have no templates
/// and are built block by block instead; jigsaw kinds beyond these need a
/// pool engine.
struct PlacementSet {
    kind: StructureKind,
    spacing: i32,
    separation: i32,
    salt: u64,
}

const PLACEMENT_SETS: &[PlacementSet] = &[
    PlacementSet {
        kind: StructureKind::RuinedPortal,
        spacing: 40,
        separation: 15,
        salt: 34222645,
    },
    PlacementSet {
        kind: StructureKind::Village,
        spacing: 34,
        separation: 8,
        salt: 10387312,
    },
    PlacementSet {
        kind: StructureKind::PillagerOutpost,
        spacing: 32,
        separation: 8,
        salt: 165745296,
    },
    PlacementSet {
        kind: StructureKind::Shipwreck,
        spacing: 24,
        separation: 4,
        salt: 165745295,
    },
    PlacementSet {
        kind: StructureKind::OceanRuin,
        spacing: 20,
        separation: 8,
        salt: 14357621,
    },
    PlacementSet {
        kind: StructureKind::AbandonedCamp,
        spacing: 37,
        separation: 8,
        salt: 91231127,
    },
    PlacementSet {
        kind: StructureKind::Igloo,
        spacing: 32,
        separation: 8,
        salt: 14357618,
    },
];

/// Procedural (non-template) structure sets with their vanilla grids.
/// Desert/jungle pyramids and swamp huts are built block by block;
/// buried treasures use spacing 1 with a frequency roll instead.
const PROCEDURAL_SETS: &[PlacementSet] = &[
    PlacementSet {
        kind: StructureKind::DesertPyramid,
        spacing: 32,
        separation: 8,
        salt: 14357617,
    },
    PlacementSet {
        kind: StructureKind::JunglePyramid,
        spacing: 32,
        separation: 8,
        salt: 14357619,
    },
    PlacementSet {
        kind: StructureKind::SwampHut,
        spacing: 32,
        separation: 8,
        salt: 14357620,
    },
    PlacementSet {
        kind: StructureKind::OceanMonument,
        spacing: 32,
        separation: 5,
        salt: 10387313,
    },
];

impl StructureKind {
    /// Substring matched against `structure/*.nbt` template keys for this kind.
    #[must_use]
    pub fn template_keyword(self) -> &'static str {
        match self {
            Self::RuinedPortal => "ruined_portal",
            Self::Village => "village",
            Self::Mineshaft => "mineshaft",
            Self::DesertPyramid => "desert_pyramid",
            Self::JunglePyramid => "jungle_pyramid",
            Self::PillagerOutpost => "pillager_outpost",
            Self::Stronghold => "stronghold",
            Self::Shipwreck => "shipwreck",
            Self::OceanRuin => "underwater_ruin",
            Self::AbandonedCamp => "campsite",
            Self::Igloo => "igloo",
            Self::SwampHut => "swamp_hut",
            Self::BuriedTreasure => "buried_treasure",
            Self::OceanMonument => "ocean_monument",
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

/// Salt used to pick one template when several match the same kind.
const STRUCTURE_TEMPLATE_SALT: u64 = 0x5354_5255_4354_0002;
/// Salt used to draw the per-region template rotation and mirror.
const STRUCTURE_TRANSFORM_SALT: u64 = 0x5354_5255_4354_0003;
/// Salt used for the pillager-outpost frequency roll (legacy_type_1 ≈ 0.2).
const STRUCTURE_OUTPOST_FREQ_SALT: u64 = 0x5354_5255_4354_0004;

/// Village template folder for a bare biome name, if that biome can host a
/// village at all. Temperate biomes use the plains variant.
fn village_folder(bare: &str) -> Option<&'static str> {
    Some(match bare {
        "desert" => "desert",
        "savanna" => "savanna",
        "snowy_plains" | "snowy_taiga" => "snowy",
        "taiga" | "old_growth_pine_taiga" | "old_growth_spruce_taiga" => "taiga",
        "plains"
        | "sunflower_plains"
        | "meadow"
        | "forest"
        | "flower_forest"
        | "birch_forest"
        | "dark_forest"
        | "dappled_forest"
        | "old_growth_birch_forest"
        | "cherry_grove"
        | "grove"
        | "windswept_forest"
        | "pale_garden" => "plains",
        _ => return None,
    })
}

/// Whether `kind` may generate in the bare biome `bare` (statistical gates
/// approximating the vanilla `has_structure/*` biome tags).
fn structure_biome_allowed(kind: StructureKind, bare: &str) -> bool {
    match kind {
        StructureKind::RuinedPortal => true,
        StructureKind::Village => village_folder(bare).is_some(),
        StructureKind::PillagerOutpost => {
            !(bare.contains("ocean")
                || bare == "river"
                || bare == "beach"
                || bare == "stony_shore"
                || bare.contains("deep_dark")
                || bare.contains("dripstone")
                || bare == "lush_caves"
                || bare == "mushroom_fields")
        }
        StructureKind::Shipwreck => {
            bare.contains("ocean") || bare == "beach" || bare == "river" || bare == "stony_shore"
        }
        StructureKind::OceanRuin => bare.contains("ocean"),
        StructureKind::Igloo => matches!(
            bare,
            "snowy_plains"
                | "icy_spikes"
                | "snowy_taiga"
                | "grove"
                | "snowy_slopes"
                | "jagged_peaks"
                | "frozen_peaks"
        ),
        StructureKind::DesertPyramid => bare == "desert",
        StructureKind::JunglePyramid => {
            matches!(bare, "jungle" | "sparse_jungle" | "bamboo_jungle")
        }
        StructureKind::SwampHut => matches!(bare, "swamp" | "mangrove_swamp"),
        StructureKind::BuriedTreasure => matches!(bare, "beach" | "stony_shore"),
        // Vanilla gate: the `has_structure/ocean_monument` biome tag
        // (`#is_deep_ocean`); the surrounding-biome tag is not modelled.
        StructureKind::OceanMonument => matches!(
            bare,
            "deep_ocean" | "deep_cold_ocean" | "deep_frozen_ocean" | "deep_lukewarm_ocean"
        ),
        StructureKind::AbandonedCamp => matches!(
            bare,
            "bamboo_jungle"
                | "birch_forest"
                | "cherry_grove"
                | "dappled_forest"
                | "flower_forest"
                | "forest"
                | "meadow"
                | "old_growth_birch_forest"
                | "old_growth_pine_taiga"
                | "old_growth_spruce_taiga"
                | "pale_garden"
                | "savanna"
                | "snowy_taiga"
                | "sparse_jungle"
                | "swamp"
                | "taiga"
                | "windswept_forest"
                | "wooded_badlands"
        ),
        _ => false,
    }
}

/// Picks a template for `kind` in `biome_name`, deterministically varying
/// between matches by region.
///
/// Village pools are restricted to the biome variant's house templates and
/// pillager outposts to whole watchtowers; shipwrecks to complete hulls and
/// ocean ruins to the big ruin templates. Unfiltered kinds match on their
/// [`StructureKind::template_keyword`].
fn template_for_kind<'a>(
    templates: &'a BTreeMap<String, ResolvedStructureTemplate>,
    kind: StructureKind,
    biome_name: &str,
    seed: i64,
    rx: i32,
    rz: i32,
) -> Option<&'a ResolvedStructureTemplate> {
    let bare = biome_name.strip_prefix("minecraft:").unwrap_or(biome_name);
    let village_prefix;
    let matches: Vec<&String> = match kind {
        StructureKind::Village => {
            village_prefix = format!("village/{}/houses/", village_folder(bare)?);
            templates
                .keys()
                .filter(|key| key.contains(&village_prefix))
                .collect()
        }
        StructureKind::PillagerOutpost => templates
            .keys()
            .filter(|key| key.contains("watchtower"))
            .collect(),
        StructureKind::Igloo => templates
            .keys()
            .filter(|key| key.as_str() == "igloo/bottom")
            .collect(),
        StructureKind::Shipwreck => templates
            .keys()
            .filter(|key| key.contains("shipwreck") && key.contains("full"))
            .collect(),
        StructureKind::OceanRuin => templates
            .keys()
            .filter(|key| key.contains("underwater_ruin/big_"))
            .collect(),
        _ => {
            let keyword = kind.template_keyword();
            templates
                .keys()
                .filter(|key| key.contains(keyword))
                .collect()
        }
    };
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

type StrongholdRingCache = std::sync::Mutex<Option<(i64, Vec<(i32, i32)>)>>;

/// Stronghold ring chunks for `seed`, memoized in a single-entry cache
/// (placement asks for the ring on every generated chunk; the trig+RNG
/// derivation is seed-fixed for a world's lifetime).
#[must_use]
pub fn stronghold_chunks(seed: i64) -> Vec<(i32, i32)> {
    static CACHE: std::sync::OnceLock<StrongholdRingCache> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((cached_seed, chunks)) = &*guard
        && *cached_seed == seed
    {
        return chunks.clone();
    }
    let computed = stronghold_chunks_uncached(seed);
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((seed, computed.clone()));
    }
    computed
}

fn stronghold_chunks_uncached(seed: i64) -> Vec<(i32, i32)> {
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
/// Vanilla structures follow terrain height maps; the generator passes a
/// chunk-independent height sampler to [`place_structures_in_chunk_with_templates`],
/// while the legacy [`place_structures_in_chunk`] wrapper (used without
/// templates) anchors at `y = 64`.
pub const STRUCTURE_TEMPLATE_ORIGIN_Y: i32 = 64;

/// Salt used for the buried-treasure frequency roll (spacing-1 set).
const STRUCTURE_TREASURE_SALT: u64 = 0x5354_5255_4354_0005;

/// Sets one world block when it falls inside chunk `(chunk_x, chunk_z)` and
/// the world height range (procedural builders clip like templates do).
fn set_world(
    col: &mut ChunkColumn,
    chunk_x: i32,
    chunk_z: i32,
    wx: i32,
    wy: i32,
    wz: i32,
    state: u16,
) {
    let (lx, lz) = (wx - chunk_x * 16, wz - chunk_z * 16);
    if (0..16).contains(&lx)
        && (0..16).contains(&lz)
        && (MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&wy)
    {
        col.set_block(lx as usize, wy, lz as usize, state);
    }
}

/// Procedural desert pyramid: stepped sandstone mass (21 wide, 12 high)
/// with chiseled accents, a south entrance tunnel, and a buried treasure
/// chamber with four chests around a TNT block.
fn build_desert_pyramid(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    for dy in 0..12 {
        let r: i32 = 10 - (dy / 2) * 2;
        for dx in -r..=r {
            for dz in -r..=r {
                let edge = dx.abs() == r || dz.abs() == r;
                let accent = edge && ((dx.abs() == r && dz.abs() == r) || dx == 0 || dz == 0);
                let block = if accent {
                    palette.chiseled_sandstone
                } else {
                    palette.sandstone
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    // Entrance: two-high corridor from the south face to the centre, then
    // a shaft down into the treasure chamber.
    for dy in 0..2 {
        for dx in -1..=0 {
            for dz in 0..=10 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for dy in -2..=-1 {
        for dx in -1..=0 {
            for dz in 0..=1 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for dx in -1..=1 {
        for dz in -1..=1 {
            for dy in -3..=-2 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for (dx, dz) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
        set_world(col, cx, cz, wx + dx, base_y - 3, wz + dz, palette.chest);
    }
    set_world(col, cx, cz, wx, base_y - 3, wz, palette.tnt);
}

/// Procedural jungle pyramid: hollow stepped mossy-cobble shell (13 wide)
/// with stone-brick corners, a south entrance and two interior chests.
#[allow(clippy::too_many_arguments)]
fn build_jungle_pyramid(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    for dy in 0..10 {
        let r: i32 = 6 - dy / 2;
        for dx in -r..=r {
            for dz in -r..=r {
                let edge = dx.abs() == r || dz.abs() == r;
                if !edge && dy < 9 {
                    continue;
                }
                let block = if dx.abs() == r && dz.abs() == r {
                    palette.stone_bricks
                } else if rng.next_float() < 0.4 {
                    palette.mossy_cobblestone
                } else {
                    palette.cobblestone
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    for dx in -1..=1 {
        for dz in -1..=1 {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 10,
                wz + dz,
                palette.stone_bricks,
            );
        }
    }
    for dy in 0..3 {
        for dx in -1..=0 {
            for dz in 4..=6 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    set_world(col, cx, cz, wx + 2, base_y + 1, wz - 2, palette.chest);
    set_world(col, cx, cz, wx - 2, base_y + 1, wz - 2, palette.chest);
}

/// Procedural swamp hut: dark-oak legs and floor over shallow water,
/// plank walls with a south door and window gaps, stepped plank roof.
fn build_swamp_hut(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    for (dx, dz) in [(-2, -2), (-2, 2), (2, -2), (2, 2)] {
        for dy in -2i32..=4 {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + dy,
                wz + dz,
                palette.dark_oak_log,
            );
        }
    }
    for dx in -2i32..=2 {
        for dz in -2i32..=2 {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 2,
                wz + dz,
                palette.dark_oak_planks,
            );
        }
    }
    for dy in 3..=5 {
        for dx in -2i32..=2 {
            for dz in -2i32..=2 {
                let edge = dx.abs() == 2 || dz.abs() == 2;
                if !edge {
                    continue;
                }
                let corner = dx.abs() == 2 && dz.abs() == 2;
                let door = dz == 2 && (-1..=0).contains(&dx) && dy <= 4;
                let window =
                    dy == 4 && !corner && !door && (dx == 0 || dz == 0 || dx.abs() == 2 && dz == 0);
                if door || window {
                    continue;
                }
                let block = if corner {
                    palette.dark_oak_log
                } else {
                    palette.dark_oak_planks
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    for (dy, r) in [(6i32, 3i32), (7, 2), (8, 1)] {
        for dx in -r..=r {
            for dz in -r..=r {
                set_world(
                    col,
                    cx,
                    cz,
                    wx + dx,
                    base_y + dy,
                    wz + dz,
                    palette.dark_oak_planks,
                );
            }
        }
    }
    set_world(col, cx, cz, wx, base_y + 9, wz, palette.dark_oak_planks);
}

/// Salt for the mineshaft frequency roll (spacing-1 set).
const STRUCTURE_MINESHAFT_SALT: u64 = 0x5354_5255_4354_0006;

/// Carves one mineshaft cell to air unless it is bedrock.
fn carve_mineshaft_cell(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    wy: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    let (lx, lz) = (wx - cx * 16, wz - cz * 16);
    if (0..16).contains(&lx)
        && (0..16).contains(&lz)
        && (MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1).contains(&wy)
        && col.get_block(lx as usize, wy, lz as usize) != palette.bedrock
    {
        col.set_block(lx as usize, wy, lz as usize, palette.air);
    }
}

/// Procedural mineshaft: a 3-wide, 3-high main corridor with oak support
/// pillars and beams every five blocks, two side branches, and an
/// occasional chest at a branch end. Rails and fences are not modelled.
/// Tunnels carve through any non-bedrock block, clipped to the generating
/// chunk like template stamps; a shaft whose origin is in this chunk does
/// not deterministically continue into neighbours (documented
/// approximation — vanilla shafts are generated per-region).
#[allow(clippy::too_many_arguments)]
fn build_mineshaft(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    let along_x = rng.next_float() < 0.5;
    let at = |along: i32, perp: i32| {
        if along_x {
            (wx + along, wz + perp)
        } else {
            (wx + perp, wz + along)
        }
    };
    for t in -8..16 {
        for p in -1..=1 {
            for dy in 0..3 {
                let (x, z) = at(t, p);
                carve_mineshaft_cell(col, cx, cz, x, base_y + dy, z, palette);
            }
        }
    }
    for t in (-5..20).step_by(5) {
        for side in [-1, 1] {
            let (x, z) = at(t, side);
            for dy in 0..3 {
                set_world(col, cx, cz, x, base_y + dy, z, palette.oak_log);
            }
        }
        for p in -1..=1 {
            let (x, z) = at(t, p);
            set_world(col, cx, cz, x, base_y + 2, z, palette.oak_planks);
        }
    }
    for _ in 0..2 {
        let t0 = -4 + rng.next_int_bounded(16) as i32;
        let side = if rng.next_float() < 0.5 { -1 } else { 1 };
        let len = 6 + rng.next_int_bounded(7) as i32;
        for s in 0..len {
            for p in -1..=1 {
                for dy in 0..3 {
                    let (x, z) = at(t0 + p, side * (2 + s));
                    carve_mineshaft_cell(col, cx, cz, x, base_y + dy, z, palette);
                }
            }
        }
        if rng.next_float() < 0.5 {
            let (x, z) = at(t0, side * (1 + len));
            set_world(col, cx, cz, x, base_y, z, palette.chest);
        }
    }
}

/// Procedural ocean monument: a 57×57 prismarine platform on the ocean
/// floor carrying a hollow main hall (33×33, sea-lantern studded brick
/// roof), four corner towers with stepped dark-prismarine caps and
/// lantern finials, and four wing boxes. This approximates the vanilla
/// monument's massing and materials only — interior rooms, the elder
/// guardian chamber and guardian spawns are not modelled. Interiors are
/// carved air (the monument is hollow), so the builder overwrites
/// terrain and water alike.
#[allow(clippy::too_many_arguments)]
fn build_ocean_monument(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    origin_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    let base_y = (origin_y - 2).clamp(MIN_WORLD_Y + 2, MAX_WORLD_Y_MINUS_1 - 24);
    // Base platform (57×57, two layers) with a dark-prismarine trim line.
    for dy in 0..=1i32 {
        for dx in -28..=28i32 {
            for dz in -28..=28i32 {
                let block = if dy == 1 && (dx.abs() == 28 || dz.abs() == 28) {
                    palette.dark_prismarine
                } else {
                    palette.prismarine
                };
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, block);
            }
        }
    }
    // One hollow box: carve its volume, then lay floor and perimeter
    // walls (`cx/cz` here are the box centre offsets from the monument
    // centre, folded into `ox`/`oz`).
    let hollow_box =
        |col: &mut ChunkColumn, ox: i32, oz: i32, hx: i32, hz: i32, y0: i32, y1: i32, wall: u16| {
            for dy in y0..=y1 {
                for dx in -hx..=hx {
                    for dz in -hz..=hz {
                        set_world(
                            col,
                            cx,
                            cz,
                            wx + ox + dx,
                            base_y + dy,
                            wz + oz + dz,
                            palette.air,
                        );
                    }
                }
            }
            for dx in -hx..=hx {
                for dz in -hz..=hz {
                    set_world(col, cx, cz, wx + ox + dx, base_y + y0, wz + oz + dz, wall);
                    if dx.abs() == hx || dz.abs() == hz {
                        for dy in y0..=y1 {
                            set_world(col, cx, cz, wx + ox + dx, base_y + dy, wz + oz + dz, wall);
                        }
                    }
                }
            }
        };
    // Main hall and wings.
    hollow_box(col, 0, 0, 16, 16, 2, 13, palette.prismarine);
    hollow_box(col, -22, 0, 6, 8, 2, 9, palette.prismarine);
    hollow_box(col, 22, 0, 6, 8, 2, 9, palette.prismarine);
    hollow_box(col, 0, -22, 8, 6, 2, 9, palette.prismarine);
    hollow_box(col, 0, 22, 8, 6, 2, 9, palette.prismarine);
    // Hall roof: prismarine-brick slab one block wider than the hall,
    // with sea lanterns studding the grid joints.
    for dx in -17..=17 {
        for dz in -17..=17 {
            let block = if dx % 8 == 0 && dz % 8 == 0 {
                palette.sea_lantern
            } else {
                palette.prismarine_bricks
            };
            set_world(col, cx, cz, wx + dx, base_y + 14, wz + dz, block);
        }
    }
    // Wing roofs.
    for (ox, oz, hx, hz) in [(-22, 0, 6, 8), (22, 0, 6, 8), (0, -22, 8, 6), (0, 22, 8, 6)] {
        for dx in -hx..=hx {
            for dz in -hz..=hz {
                set_world(
                    col,
                    cx,
                    cz,
                    wx + ox + dx,
                    base_y + 10,
                    wz + oz + dz,
                    palette.prismarine_bricks,
                );
            }
        }
    }
    // Corner towers with stepped caps and lantern finials.
    for (ox, oz) in [(-22, -22), (-22, 22), (22, -22), (22, 22)] {
        hollow_box(col, ox, oz, 5, 5, 2, 17, palette.prismarine);
        for (dy, half) in [(18, 5), (19, 3), (20, 1)] {
            for dx in -half..=half {
                for dz in -half..=half {
                    set_world(
                        col,
                        cx,
                        cz,
                        wx + ox + dx,
                        base_y + dy,
                        wz + oz + dz,
                        palette.dark_prismarine,
                    );
                }
            }
        }
        set_world(
            col,
            cx,
            cz,
            wx + ox,
            base_y + 21,
            wz + oz,
            palette.sea_lantern,
        );
    }
    // Sea-lantern studs in the hall walls at mid-height.
    for along in (-16..=16).step_by(4) {
        for (dx, dz) in [(along, -16), (along, 16), (-16, along), (16, along)] {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 8,
                wz + dz,
                palette.sea_lantern,
            );
        }
    }
    // South entrance: gaps in the hall's south wall (wz+16) and in the
    // south wing's outer wall (wz+28), so the hall is reachable from
    // outside through the wing interior.
    for dx in -1..=1 {
        for dy in 2..=4 {
            set_world(col, cx, cz, wx + dx, base_y + dy, wz + 16, palette.air);
            set_world(col, cx, cz, wx + dx, base_y + dy, wz + 28, palette.air);
        }
    }
}

/// Procedural stronghold portal room: a carved stone-brick chamber
/// (13×11 footprint, 8 high) around a lava basin, a raised platform and
/// the 12-block end-portal frame ring (eye-less; inserting eyes and
/// activation are handled by the portal interaction code). A short
/// entrance corridor leaves the south wall. This is an approximation of
/// the vanilla portal room only — the rest of the stronghold (corridors,
/// rooms, library) is not modelled. The room is carved out of whatever
/// terrain is present, unlike the above-ground procedural builders.
fn build_stronghold_portal_room(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    base_y: i32,
    wz: i32,
    palette: &StructurePalette,
) {
    // Carve the chamber volume out of the rock. The corridor stub is
    // carved only up to its ceiling (dy3) so no void is left above it.
    for dy in 0..=7 {
        for dx in -6..=6 {
            for dz in -5..=5 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    for dy in 0..=3 {
        for dx in -2..=1 {
            for dz in 6..=11 {
                set_world(col, cx, cz, wx + dx, base_y + dy, wz + dz, palette.air);
            }
        }
    }
    let wall_block = |dx: i32, dy: i32, dz: i32| {
        if (dx.abs() == 6 && dz.abs() == 5) || (dy == 3 && (dx == 0 || dz == 0)) {
            palette.mossy_cobblestone
        } else {
            palette.stone_bricks
        }
    };
    // Floor, ceiling and perimeter walls (2-wide doorway in the south
    // wall at dy 1..=2, aligned with the corridor stub).
    for dx in -6..=6 {
        for dz in -5..=5 {
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.stone_bricks);
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 7,
                wz + dz,
                palette.stone_bricks,
            );
            if dx.abs() == 6 || dz.abs() == 5 {
                for dy in 1..=6 {
                    if dz == 5 && (-1..=0).contains(&dx) && dy <= 2 {
                        continue;
                    }
                    set_world(
                        col,
                        cx,
                        cz,
                        wx + dx,
                        base_y + dy,
                        wz + dz,
                        wall_block(dx, dy, dz),
                    );
                }
            }
        }
    }
    // Corridor stub: stone floor/ceiling/walls, open 2-wide bore.
    for dz in 6..=11 {
        for dx in -2..=1 {
            set_world(col, cx, cz, wx + dx, base_y, wz + dz, palette.stone_bricks);
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 3,
                wz + dz,
                palette.stone_bricks,
            );
        }
        for dy in 1..=2 {
            set_world(
                col,
                cx,
                cz,
                wx - 2,
                base_y + dy,
                wz + dz,
                palette.stone_bricks,
            );
            set_world(
                col,
                cx,
                cz,
                wx + 1,
                base_y + dy,
                wz + dz,
                palette.stone_bricks,
            );
        }
    }
    // Lava basin under the platform, one step up onto it from the south.
    for dx in -3..=3 {
        for dz in -2..=2 {
            set_world(col, cx, cz, wx + dx, base_y + 1, wz + dz, palette.lava);
        }
    }
    for dx in -1..=1 {
        set_world(
            col,
            cx,
            cz,
            wx + dx,
            base_y + 1,
            wz + 3,
            palette.stone_bricks,
        );
    }
    // Raised platform (5×5) over the basin.
    for dx in -2..=2 {
        for dz in -2..=2 {
            set_world(
                col,
                cx,
                cz,
                wx + dx,
                base_y + 2,
                wz + dz,
                palette.stone_bricks,
            );
        }
    }
    // The 12 end-portal frame blocks: three per side around the 3×3
    // opening, corners left empty (matching the portal activation ring).
    for offset in -1..=1 {
        for (fx, fz) in [(offset, -2), (offset, 2), (-2, offset), (2, offset)] {
            set_world(
                col,
                cx,
                cz,
                wx + fx,
                base_y + 3,
                wz + fz,
                palette.end_portal_frame,
            );
        }
    }
}

/// Places structures in chunk `(cx, cz)`, using datapack templates and
/// procedural builders.
///
/// Each entry of [`PLACEMENT_SETS`] is evaluated on its own vanilla
/// random-spread grid (`spacing`/`separation`/`salt`): the candidate chunk
/// for every neighbouring region is computed, and a structure is placed only
/// when the candidate lies in or next to this chunk, the biome at the origin
/// passes the kind's gate, and a matching template exists. Kinds without a
/// whole-structure template place nothing — there is no placeholder
/// geometry. [`PROCEDURAL_SETS`] (desert/jungle pyramids, swamp huts) are
/// built block by block instead, buried treasures use their spacing-1
/// frequency set, mineshafts a per-chunk roll, and strongholds get a
/// procedural portal room at each of the 128 ring-start chunks. Origin biome and
/// origin height both come from chunk-independent samplers, so a structure
/// spilling across a chunk border uses one decision and one base Y.
#[allow(clippy::too_many_arguments)]
pub fn place_structures_in_chunk_with_templates(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    biome_at: &dyn Fn(i32, i32) -> &'static str,
    height_at: &dyn Fn(i32, i32) -> i32,
    palette: &StructurePalette,
    templates: &BTreeMap<String, ResolvedStructureTemplate>,
) {
    // Buried treasure (spacing-1 set, frequency 0.01, locate offset [9,0,9]):
    // a chest buried two blocks under a sand patch on beach/stony shores.
    {
        let wx = cx * 16 + 9;
        let wz = cz * 16 + 9;
        let biome_name = biome_at(wx, wz);
        let bare = biome_name.strip_prefix("minecraft:").unwrap_or(biome_name);
        if structure_biome_allowed(StructureKind::BuriedTreasure, bare) {
            let mut rng =
                Xoroshiro128PlusPlus::from_seed(
                    region_seed(seed, cx, cz, STRUCTURE_TREASURE_SALT) as i64
                );
            if rng.next_double() < 0.01 {
                let sy = height_at(wx, wz).clamp(MIN_WORLD_Y, MAX_WORLD_Y_MINUS_1);
                for dx in -2i32..=2 {
                    for dz in -2i32..=2 {
                        if dx * dx + dz * dz <= 4 {
                            set_world(col, cx, cz, wx + dx, sy, wz + dz, palette.sand);
                        }
                    }
                }
                set_world(col, cx, cz, wx, sy - 2, wz, palette.chest);
            }
        }
    }
    // Mineshafts (spacing-1 set, frequency 0.004, approximated as a
    // per-chunk Bernoulli roll).
    {
        let mut rng =
            Xoroshiro128PlusPlus::from_seed(
                region_seed(seed, cx, cz, STRUCTURE_MINESHAFT_SALT) as i64
            );
        if rng.next_double() < 0.004 {
            let wx = cx * 16 + 8;
            let wz = cz * 16 + 8;
            let top = height_at(wx, wz).clamp(MIN_WORLD_Y, MAX_WORLD_Y_MINUS_1);
            let base_y = (top - 10 - rng.next_int_bounded(16) as i32)
                .clamp(MIN_WORLD_Y + 3, MAX_WORLD_Y_MINUS_1 - 3);
            build_mineshaft(col, cx, cz, wx, base_y, wz, palette, &mut rng);
        }
    }
    // Stronghold portal rooms at the 128 ring-start chunks (see
    // `stronghold_chunks`). Neighbouring chunks rebuild the same room
    // from the ring chunk's centre so border spill is clipped
    // consistently; the chamber sits below the surface sampler height.
    for &(scx, scz) in &stronghold_chunks(seed) {
        if (scx - cx).abs() > 1 || (scz - cz).abs() > 1 {
            continue;
        }
        let wx = scx * 16 + 8;
        let wz = scz * 16 + 8;
        let surface = height_at(wx, wz).clamp(MIN_WORLD_Y, MAX_WORLD_Y_MINUS_1);
        let base_y = (surface - 24).clamp(MIN_WORLD_Y + 4, MAX_WORLD_Y_MINUS_1 - 7);
        build_stronghold_portal_room(col, cx, cz, wx, base_y, wz, palette);
    }
    for set in PLACEMENT_SETS {
        let rx0 = cx.div_euclid(set.spacing);
        let rz0 = cz.div_euclid(set.spacing);
        for drx in -1..=1 {
            for drz in -1..=1 {
                let (rx, rz) = (rx0 + drx, rz0 + drz);
                let (scx, scz) =
                    region_structure_chunk(seed, rx, rz, set.spacing, set.separation, set.salt);
                if (scx - cx).abs() > 1 || (scz - cz).abs() > 1 {
                    continue;
                }
                let wx = scx * 16 + 8;
                let wz = scz * 16 + 8;
                // Biome gate/template choice use the ORIGIN biome (sampled
                // chunk-independently), never the generating chunk's clamped
                // column, so neighbouring chunks make the same decision for
                // a structure that spills across their border.
                let biome_name = biome_at(wx, wz);
                let bare = biome_name.strip_prefix("minecraft:").unwrap_or(biome_name);
                if !structure_biome_allowed(set.kind, bare) {
                    continue;
                }
                if set.kind == StructureKind::PillagerOutpost {
                    // legacy_type_1 frequency ≈ 0.2, approximated as a
                    // per-candidate Bernoulli roll.
                    let mut rng = Xoroshiro128PlusPlus::from_seed(region_seed(
                        seed,
                        rx,
                        rz,
                        STRUCTURE_OUTPOST_FREQ_SALT,
                    ) as i64);
                    if rng.next_double() >= 0.2 {
                        continue;
                    }
                }
                let Some(template) =
                    template_for_kind(templates, set.kind, biome_name, seed, rx, rz)
                else {
                    continue;
                };
                let (rotation, mirror) = structure_transform_at(seed, rx, rz);
                let origin_y = height_at(wx, wz).clamp(MIN_WORLD_Y, MAX_WORLD_Y_MINUS_1);
                if set.kind == StructureKind::Igloo {
                    // Igloos are three stacked templates sharing one
                    // transform; place all three or nothing.
                    if let (Some(middle), Some(top)) =
                        (templates.get("igloo/middle"), templates.get("igloo/top"))
                    {
                        place_template_clipped(
                            col,
                            cx,
                            cz,
                            [wx, origin_y, wz],
                            template,
                            rotation,
                            mirror,
                        );
                        let mid_y = origin_y + template.size[1];
                        place_template_clipped(
                            col,
                            cx,
                            cz,
                            [wx, mid_y, wz],
                            middle,
                            rotation,
                            mirror,
                        );
                        let top_y = mid_y + middle.size[1];
                        place_template_clipped(col, cx, cz, [wx, top_y, wz], top, rotation, mirror);
                    }
                    continue;
                }
                place_template_clipped(col, cx, cz, [wx, origin_y, wz], template, rotation, mirror);
            }
        }
    }
    for set in PROCEDURAL_SETS {
        let rx0 = cx.div_euclid(set.spacing);
        let rz0 = cz.div_euclid(set.spacing);
        // Ocean monuments span 57 blocks, so chunks up to two away from
        // the candidate chunk must rebuild (and clip) their share.
        let reach = if set.kind == StructureKind::OceanMonument {
            2
        } else {
            1
        };
        for drx in -1..=1 {
            for drz in -1..=1 {
                let (rx, rz) = (rx0 + drx, rz0 + drz);
                let (scx, scz) =
                    region_structure_chunk(seed, rx, rz, set.spacing, set.separation, set.salt);
                if (scx - cx).abs() > reach || (scz - cz).abs() > reach {
                    continue;
                }
                let wx = scx * 16 + 8;
                let wz = scz * 16 + 8;
                let biome_name = biome_at(wx, wz);
                let bare = biome_name.strip_prefix("minecraft:").unwrap_or(biome_name);
                if !structure_biome_allowed(set.kind, bare) {
                    continue;
                }
                let origin_y = height_at(wx, wz).clamp(MIN_WORLD_Y, MAX_WORLD_Y_MINUS_1);
                match set.kind {
                    StructureKind::DesertPyramid => {
                        build_desert_pyramid(col, cx, cz, wx, origin_y, wz, palette)
                    }
                    StructureKind::JunglePyramid => {
                        let mut rng = Xoroshiro128PlusPlus::from_seed(region_seed(
                            seed,
                            rx,
                            rz,
                            STRUCTURE_TRANSFORM_SALT,
                        )
                            as i64);
                        build_jungle_pyramid(col, cx, cz, wx, origin_y, wz, palette, &mut rng)
                    }
                    StructureKind::SwampHut => {
                        build_swamp_hut(col, cx, cz, wx, origin_y, wz, palette)
                    }
                    StructureKind::OceanMonument => {
                        build_ocean_monument(col, cx, cz, wx, origin_y, wz, palette)
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Places structures in chunk `(cx, cz)` without any datapack templates.
///
/// With no templates resolved this is a no-op: structures only appear when
/// the generator was built from the datapack (see
/// [`place_structures_in_chunk_with_templates`]).
pub fn place_structures_in_chunk(
    seed: i64,
    cx: i32,
    cz: i32,
    col: &mut ChunkColumn,
    palette: &StructurePalette,
) {
    place_structures_in_chunk_with_templates(
        seed,
        cx,
        cz,
        col,
        &|_, _| "minecraft:plains",
        &|_, _| STRUCTURE_TEMPLATE_ORIGIN_Y,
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
            ("village/plains/houses/small_house_1".to_owned(), template),
        ]);
        assert!(
            template_for_kind(
                &templates,
                StructureKind::RuinedPortal,
                "minecraft:plains",
                1,
                0,
                0
            )
            .is_some()
        );
        assert!(
            template_for_kind(
                &templates,
                StructureKind::Village,
                "minecraft:plains",
                1,
                0,
                0
            )
            .is_some()
        );
        assert!(
            template_for_kind(
                &templates,
                StructureKind::DesertPyramid,
                "minecraft:desert",
                1,
                0,
                0
            )
            .is_some()
        );
        assert!(
            template_for_kind(
                &templates,
                StructureKind::PillagerOutpost,
                "minecraft:plains",
                1,
                0,
                0
            )
            .is_none()
        );
    }

    #[test]
    fn empty_template_map_places_nothing() {
        let palette = StructurePalette::default();
        let mut legacy = ChunkColumn::flat();
        place_structures_in_chunk(7, 0, 0, &mut legacy, &palette);
        let mut wrapped = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            7,
            0,
            0,
            &mut wrapped,
            &|_, _| "minecraft:plains",
            &|_, _| STRUCTURE_TEMPLATE_ORIGIN_Y,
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
        // And both are identical to the untouched flat column: no
        // placeholder geometry is stamped anywhere.
        let flat = ChunkColumn::flat();
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_eq!(
                        wrapped.get_block(x, y, z),
                        flat.get_block(x, y, z),
                        "empty templates changed ({x}, {y}, {z})"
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
        templates.insert(
            "village/plains/houses/test_house".to_owned(),
            template.clone(),
        );
        templates.insert("ruined_portal/test".to_owned(), template.clone());
        // Find a seed whose village-set candidate for region (0, 0) is chunk (0, 0).
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 34, 8, 10387312) == (0, 0))
            .expect("a seed with a village origin inside chunk (0, 0)");
        let height_at = |wx: i32, wz: i32| {
            if wx == 8 && wz == 8 { 70 } else { MIN_WORLD_Y }
        };
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:plains",
            &height_at,
            &palette,
            &templates,
        );
        assert_eq!(col.get_block(8, 70, 8), state);
        assert_eq!(col.get_block(8, STRUCTURE_TEMPLATE_ORIGIN_Y, 8), 0);
        assert_ne!(col.get_block(8, 70, 8), palette.obsidian);

        // Heights beyond the world bounds are clamped into the buildable range.
        let height_at_clamped = |wx: i32, wz: i32| {
            if wx == 8 && wz == 8 {
                MAX_WORLD_Y_MINUS_1 + 50
            } else {
                MIN_WORLD_Y
            }
        };
        let mut clamped = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut clamped,
            &|_, _| "minecraft:plains",
            &height_at_clamped,
            &palette,
            &templates,
        );
        assert_eq!(clamped.get_block(8, MAX_WORLD_Y_MINUS_1, 8), state);
    }

    #[test]
    fn desert_pyramid_builds_tiers_entrance_and_chamber() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        build_desert_pyramid(&mut col, 0, 0, 8, 70, 8, &palette);
        assert_eq!(col.get_block(0, 70, 0), palette.sandstone);
        assert_eq!(col.get_block(8, 74, 2), palette.chiseled_sandstone);
        // Centre ground floor is the entrance corridor endpoint.
        assert_eq!(col.get_block(8, 70, 8), 0);
        assert_eq!(col.get_block(9, 67, 9), palette.chest);
        assert_eq!(col.get_block(8, 67, 8), palette.tnt);
        // Entrance corridor runs from the south face to the centre.
        assert_eq!(col.get_block(8, 70, 15), 0);
    }

    #[test]
    fn swamp_hut_builds_legs_floor_and_roof() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        build_swamp_hut(&mut col, 0, 0, 8, 70, 8, &palette);
        assert_eq!(col.get_block(6, 68, 6), palette.dark_oak_log);
        assert_eq!(col.get_block(8, 72, 8), palette.dark_oak_planks);
        assert_eq!(col.get_block(8, 79, 8), palette.dark_oak_planks);
        // Door opening on the south wall stays air.
        assert_eq!(col.get_block(8, 73, 10), 0);
    }

    #[test]
    fn village_template_follows_the_biome_variant() {
        let template = ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], 1)],
        };
        let templates = BTreeMap::from([
            (
                "village/taiga/houses/taiga_house".to_owned(),
                template.clone(),
            ),
            (
                "village/plains/houses/plains_house".to_owned(),
                template.clone(),
            ),
        ]);
        // Old-growth taiga villages use taiga houses, not plains houses.
        assert!(
            template_for_kind(
                &templates,
                StructureKind::Village,
                "minecraft:old_growth_spruce_taiga",
                1,
                0,
                0
            )
            .is_some()
        );
        let plains_only =
            BTreeMap::from([("village/plains/houses/plains_house".to_owned(), template)]);
        assert!(
            template_for_kind(
                &plains_only,
                StructureKind::Village,
                "minecraft:old_growth_spruce_taiga",
                1,
                0,
                0
            )
            .is_none(),
            "taiga biome must not fall back to plains houses"
        );
    }

    #[test]
    fn village_candidate_in_ocean_biome_places_nothing() {
        let palette = StructurePalette::default();
        let template = ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], 77)],
        };
        let templates = BTreeMap::from([("village/plains/houses/test_house".to_owned(), template)]);
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 34, 8, 10387312) == (0, 0))
            .expect("a seed with a village origin inside chunk (0, 0)");
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:ocean",
            &|_, _| 70,
            &palette,
            &templates,
        );
        let flat = ChunkColumn::flat();
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_eq!(
                        col.get_block(x, y, z),
                        flat.get_block(x, y, z),
                        "ocean biome gate leaked at ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    #[test]
    fn jungle_pyramid_builds_hollow_shell_with_chests() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        let mut rng = Xoroshiro128PlusPlus::from_seed(3);
        build_jungle_pyramid(&mut col, 0, 0, 8, 70, 8, &palette, &mut rng);
        let edge = col.get_block(8, 70, 2);
        assert!(edge == palette.cobblestone || edge == palette.mossy_cobblestone);
        assert_eq!(col.get_block(14, 70, 14), palette.stone_bricks);
        assert_eq!(col.get_block(8, 71, 8), 0, "interior must stay hollow");
        assert_eq!(col.get_block(10, 71, 6), palette.chest);
        assert_eq!(col.get_block(7, 70, 14), 0, "entrance must be carved");
    }

    #[test]
    fn igloo_stacks_three_templates_or_places_nothing() {
        let palette = StructurePalette::default();
        let part = |state: u16| ResolvedStructureTemplate {
            size: [1, 1, 1],
            blocks: vec![([0, 0, 0], state)],
        };
        let templates = BTreeMap::from([
            ("igloo/bottom".to_owned(), part(11)),
            ("igloo/middle".to_owned(), part(22)),
            ("igloo/top".to_owned(), part(33)),
        ]);
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 32, 8, 14357618) == (0, 0))
            .expect("a seed with an igloo origin inside chunk (0, 0)");
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:snowy_plains",
            &|_, _| 70,
            &palette,
            &templates,
        );
        assert_eq!(col.get_block(8, 70, 8), 11);
        assert_eq!(col.get_block(8, 71, 8), 22);
        assert_eq!(col.get_block(8, 72, 8), 33);

        let incomplete: BTreeMap<String, ResolvedStructureTemplate> = BTreeMap::from([
            ("igloo/bottom".to_owned(), part(11)),
            ("igloo/middle".to_owned(), part(22)),
        ]);
        let mut bare = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut bare,
            &|_, _| "minecraft:snowy_plains",
            &|_, _| 70,
            &palette,
            &incomplete,
        );
        assert_eq!(
            bare.get_block(8, 70, 8),
            0,
            "incomplete igloo must place nothing"
        );
        assert_eq!(bare.get_block(8, 71, 8), 0);
    }

    #[test]
    fn buried_treasure_places_chest_under_sand_on_beach_only() {
        let palette = StructurePalette::default();
        let seed = (0..100_000)
            .find(|&candidate| {
                let mut rng = Xoroshiro128PlusPlus::from_seed(region_seed(
                    candidate,
                    0,
                    0,
                    STRUCTURE_TREASURE_SALT,
                ) as i64);
                rng.next_double() < 0.01
            })
            .expect("a seed passing the treasure frequency roll");
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:beach",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        assert_eq!(col.get_block(9, 68, 9), palette.chest);
        assert_eq!(col.get_block(9, 70, 9), palette.sand);

        let mut ocean = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut ocean,
            &|_, _| "minecraft:ocean",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        assert_ne!(ocean.get_block(9, 68, 9), palette.chest);
    }

    #[test]
    fn desert_pyramid_is_gated_to_desert_biomes() {
        let palette = StructurePalette::default();
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 32, 8, 14357617) == (0, 0))
            .expect("a seed with a desert pyramid origin inside chunk (0, 0)");
        let mut col = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut col,
            &|_, _| "minecraft:ocean",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_ne!(
                        col.get_block(x, y, z),
                        palette.sandstone,
                        "pyramid built in ocean at ({x}, {y}, {z})"
                    );
                }
            }
        }
    }

    #[test]
    fn mineshaft_carves_tunnel_with_supports() {
        let palette = StructurePalette::default();
        let mut placed_chest = false;
        for seed in 0..50i64 {
            let mut col = ChunkColumn::flat();
            let mut rng = Xoroshiro128PlusPlus::from_seed(seed);
            build_mineshaft(&mut col, 0, 0, 8, 56, 8, &palette, &mut rng);
            assert_eq!(col.get_block(8, 57, 8), palette.air, "tunnel not carved");
            let mut logs = 0;
            let mut chests = 0;
            for x in 0..16 {
                for z in 0..16 {
                    for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                        match col.get_block(x, y, z) {
                            b if b == palette.oak_log => logs += 1,
                            b if b == palette.chest => chests += 1,
                            _ => {}
                        }
                    }
                }
            }
            assert!(logs > 0, "no support pillars for seed {seed}");
            if chests > 0 {
                placed_chest = true;
                break;
            }
        }
        assert!(placed_chest, "no seed in 0..50 placed a branch chest");
    }

    #[test]
    fn stronghold_portal_room_carves_chamber_with_frame_ring() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        build_stronghold_portal_room(&mut col, 0, 0, 8, 40, 8, &palette);
        // Floor and ceiling slabs.
        assert_eq!(col.get_block(8, 40, 8), palette.stone_bricks);
        assert_eq!(col.get_block(8, 47, 8), palette.stone_bricks);
        // Chamber carved: centre column is lava basin (dy1), platform
        // (dy2), then open portal well (dy3..=6) under the ceiling.
        assert_eq!(col.get_block(8, 41, 8), palette.lava);
        assert_eq!(col.get_block(8, 42, 8), palette.stone_bricks);
        assert_eq!(col.get_block(8, 43, 8), 0);
        assert_eq!(col.get_block(8, 44, 8), 0);
        // Exactly the 12 ring positions hold frame blocks at dy3 (the
        // activation ring in `portals::try_activate_end_portal`), and
        // all four corners are empty.
        for offset in -1..=1 {
            for (fx, fz) in [(offset, -2), (offset, 2), (-2, offset), (2, offset)] {
                assert_eq!(
                    col.get_block((8 + fx) as usize, 43, (8 + fz) as usize),
                    palette.end_portal_frame,
                    "missing frame at ({fx}, {fz})"
                );
            }
        }
        for (fx, fz) in [(-2, -2), (-2, 2), (2, -2), (2, 2)] {
            assert_eq!(col.get_block((8 + fx) as usize, 43, (8 + fz) as usize), 0);
        }
        // South doorway and corridor bore stay open; corridor wall is stone.
        assert_eq!(col.get_block(8, 41, 13), 0);
        assert_eq!(col.get_block(8, 41, 15), 0);
        assert_eq!(col.get_block(6, 41, 15), palette.stone_bricks);
        // Ring placement integration: a ring chunk gains a portal room
        // below the surface sampler height.
        let seed = 777_2026;
        let (scx, scz) = stronghold_chunks(seed)[0];
        let mut ring = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            scx,
            scz,
            &mut ring,
            &|_, _| "minecraft:plains",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        let mut ring_frames = 0;
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    if ring.get_block(x, y, z) == palette.end_portal_frame {
                        ring_frames += 1;
                    }
                }
            }
        }
        assert_eq!(ring_frames, 12, "portal room must place its 12 frames");

        // The south-neighbour chunk rebuilds the same room (base_y=46
        // from the height sampler) and receives the corridor spill at
        // local z=0..3 (dz 6..11 relative to the ring-chunk centre;
        // the chamber and doorway sit in the ring chunk itself).
        let mut south = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            scx,
            scz + 1,
            &mut south,
            &|_, _| "minecraft:plains",
            &|_, _| 70,
            &palette,
            &BTreeMap::new(),
        );
        assert_eq!(south.get_block(7, 47, 0), 0, "corridor bore must carve");
        assert_eq!(
            south.get_block(6, 47, 0),
            palette.stone_bricks,
            "corridor wall must be rebuilt in the neighbour chunk"
        );
        // No void above the corridor ceiling in the neighbour chunk.
        assert_ne!(south.get_block(7, 51, 0), 0);
    }

    #[test]
    fn ocean_monument_builds_platform_hall_and_lanterns() {
        let palette = StructurePalette::default();
        let mut col = ChunkColumn::flat();
        build_ocean_monument(&mut col, 0, 0, 8, 42, 8, &palette);
        // base_y = origin_y - 2 = 40: platform slab at dy0, hall roof at
        // dy14 (y=54) with a sea lantern stud at its centre grid joint.
        assert_eq!(col.get_block(8, 40, 8), palette.prismarine);
        assert_eq!(col.get_block(0, 40, 0), palette.prismarine);
        assert_eq!(col.get_block(8, 54, 8), palette.sea_lantern);
        assert_eq!(col.get_block(9, 54, 8), palette.prismarine_bricks);
        // Hall interior is carved air (flat terrain was solid here).
        assert_eq!(col.get_block(8, 45, 8), 0);
        assert_eq!(col.get_block(8, 50, 8), 0);

        // Placement integration: deep-ocean biome gate on the procedural
        // set (spacing 32, separation 5, salt 10387313).
        let seed = (0..10_000)
            .find(|&candidate| region_structure_chunk(candidate, 0, 0, 32, 5, 10387313) == (0, 0))
            .expect("a seed with a monument candidate in chunk (0, 0)");
        let mut placed = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut placed,
            &|_, _| "minecraft:deep_ocean",
            &|_, _| 40,
            &palette,
            &BTreeMap::new(),
        );
        let mut bricks = 0;
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    if placed.get_block(x, y, z) == palette.prismarine_bricks {
                        bricks += 1;
                    }
                }
            }
        }
        assert!(bricks > 0, "monument roof must reach the candidate chunk");

        // Wrong biome: nothing built.
        let mut ocean = ChunkColumn::flat();
        place_structures_in_chunk_with_templates(
            seed,
            0,
            0,
            &mut ocean,
            &|_, _| "minecraft:ocean",
            &|_, _| 40,
            &palette,
            &BTreeMap::new(),
        );
        for x in 0..16 {
            for z in 0..16 {
                for y in MIN_WORLD_Y..=MAX_WORLD_Y_MINUS_1 {
                    assert_ne!(ocean.get_block(x, y, z), palette.prismarine_bricks);
                }
            }
        }

        // Reach: chunks two away from the candidate still receive their
        // platform strip (footprint ±28 around the candidate centre).
        for (ccx, local_x) in [(2, 0usize), (-2, 15usize)] {
            let mut edge = ChunkColumn::flat();
            place_structures_in_chunk_with_templates(
                seed,
                ccx,
                0,
                &mut edge,
                &|_, _| "minecraft:deep_ocean",
                &|_, _| 40,
                &palette,
                &BTreeMap::new(),
            );
            assert_eq!(
                edge.get_block(local_x, 38, 8),
                palette.prismarine,
                "platform strip missing in reach-2 chunk {ccx}"
            );
        }

        // Tower finial + wing/entrance geometry, seen from the chunks
        // that actually contain them (centre world (8, 8), base_y=40).
        let mut tower_chunk = ChunkColumn::flat();
        build_ocean_monument(&mut tower_chunk, 1, 1, 8, 42, 8, &palette);
        // South-east tower finial at world (30, 61, 30) -> local (14, 14).
        assert_eq!(tower_chunk.get_block(14, 61, 14), palette.sea_lantern);
        // Its north wall at world (30, 50, 25) -> local (14, 50, 9).
        assert_eq!(tower_chunk.get_block(14, 50, 9), palette.prismarine);

        let mut wing_chunk = ChunkColumn::flat();
        build_ocean_monument(&mut wing_chunk, 0, 1, 8, 42, 8, &palette);
        // South wing roof at world (8, 50, 31) -> local (8, 50, 15).
        assert_eq!(wing_chunk.get_block(8, 50, 15), palette.prismarine_bricks);
        // Entrance gaps: hall south wall world z=24 -> local 8; wing
        // outer wall world z=36 -> local 4. Both open at dy2..=4.
        assert_eq!(wing_chunk.get_block(8, 43, 8), 0);
        assert_eq!(wing_chunk.get_block(8, 43, 4), 0);

        // Clamp: an absurd origin height keeps the finial inside the
        // world (base_y clamped to MAX-1-24, finial at +21).
        let mut clamped = ChunkColumn::flat();
        build_ocean_monument(&mut clamped, 1, 1, 8, 1000, 8, &palette);
        assert_eq!(
            clamped.get_block(14, MAX_WORLD_Y_MINUS_1 - 3, 14),
            palette.sea_lantern
        );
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
