//! Vanilla Nether (`minecraft:the_nether`, `Y = 0..128`) generator.
//!
//! Structures (Wave 20 Agent 2, clean-room per
//! `docs/plans/CLEAN_ROOM_WORLDGEN_SPEC.md` §1.2/§7): code-built Nether
//! fortress, bastion remnant (4 variants), nether fossil and nether
//! ruined portal. Placement is a pure function of
//! `(seed, start_chunk)` via [`region_structure_chunk`]; per chunk only
//! the few regions that can reach the chunk are examined, and every
//! block is clipped to the chunk being generated, so generation order
//! cannot affect the result. The same structure pass runs on the
//! heuristic and datapack terrain paths. Fortress Y sits at 56..76,
//! inside the heuristic `0..128` window and the `0..256` dimension
//! window. Loot/spawner *contents and entity spawns* are not wired
//! here (chunk generation returns blocks only); spawner/chest blocks
//! are placed and their positions are pure functions of the start.

use std::collections::BTreeMap;

use rad_core::registry_provider::RegistryProvider;

use super::datapack::VanillaDatapack;
use super::density::{DensityFunction, NoiseChunk};
use super::density_json::DensityResolver;
use super::noise::NormalNoise;
use super::random::Xoroshiro128PlusPlus;
use super::structures::region_structure_chunk;
use super::surface::{SurfaceRule, SurfaceRuleParser};
use crate::world_core::anvil::{ChunkColumn, ChunkSection};
use crate::world_core::worldgen::OVERWORLD_SECTIONS;

pub const NETHER_LAVA_LEVEL: i32 = 31;

/// Highest Y a glowstone cluster anchor may sit at (below the bedrock
/// ceiling band, which starts at Y 123 in the heuristic path).
const GLOWSTONE_MAX_Y: i32 = 122;
/// Lowest Y a glowstone cluster anchor may sit at.
const GLOWSTONE_MIN_Y: i32 = 86;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetherBiome {
    NetherWastes,
    CrimsonForest,
    WarpedForest,
    SoulSandValley,
    BasaltDeltas,
}

#[derive(Debug, Clone, Copy)]
pub struct NetherBlockPalette {
    pub air: u16,
    pub bedrock: u16,
    pub netherrack: u16,
    pub lava: u16,
    pub soul_sand: u16,
    pub basalt: u16,
    pub blackstone: u16,
    pub crimson_nylium: u16,
    pub warped_nylium: u16,
    pub nether_quartz_ore: u16,
    pub nether_gold_ore: u16,
    pub ancient_debris: u16,
    pub nether_bricks: u16,
    /// Glowstone state ID (ceiling clusters placed by the decoration pass).
    pub glowstone: u16,
    /// Gravel state ID (nether-wastes surface patches).
    pub gravel: u16,
    /// Chest / spawner / obsidian-family states used by the procedural
    /// structures. `from_worldgen` maps those the shared
    /// [`crate::world_core::worldgen::WorldgenPalette`] already resolves;
    /// states it does not carry yet (bone, wart, magma, polished
    /// blackstone) fall back to a thematically nearest resolved state
    /// there — extending `WorldgenPalette` is coordinator scope, the
    /// `Default` palette carries distinct IDs for every one.
    pub chest: u16,
    pub spawner: u16,
    pub obsidian: u16,
    pub crying_obsidian: u16,
    pub gold_block: u16,
    pub bone_block: u16,
    pub nether_wart: u16,
    pub magma_block: u16,
    pub polished_blackstone_bricks: u16,
    pub polished_blackstone: u16,
    /// Biome registry IDs for the Nether dimension.
    pub biomes: super::biome_ids::BiomeIds,
}

impl Default for NetherBlockPalette {
    fn default() -> Self {
        Self {
            air: 0,
            bedrock: 1,
            netherrack: 39,
            lava: 10,
            soul_sand: 40,
            basalt: 41,
            blackstone: 42,
            crimson_nylium: 43,
            warped_nylium: 44,
            nether_quartz_ore: 45,
            nether_gold_ore: 46,
            ancient_debris: 47,
            nether_bricks: 48,
            glowstone: 52,
            gravel: 53,
            chest: 60,
            spawner: 61,
            obsidian: 62,
            crying_obsidian: 63,
            gold_block: 64,
            bone_block: 65,
            nether_wart: 66,
            magma_block: 67,
            polished_blackstone_bricks: 68,
            polished_blackstone: 69,
            biomes: super::biome_ids::BiomeIds::default(),
        }
    }
}

impl NetherBlockPalette {
    #[must_use]
    pub fn from_worldgen(pal: &crate::world_core::worldgen::WorldgenPalette) -> Self {
        Self {
            air: pal.air,
            bedrock: pal.bedrock,
            netherrack: pal.netherrack,
            lava: pal.lava,
            soul_sand: pal.soul_sand,
            basalt: pal.basalt,
            blackstone: pal.blackstone,
            crimson_nylium: pal.crimson_nylium,
            warped_nylium: pal.warped_nylium,
            nether_quartz_ore: pal.nether_quartz_ore,
            nether_gold_ore: pal.nether_gold_ore,
            ancient_debris: pal.ancient_debris,
            nether_bricks: pal.nether_bricks,
            glowstone: pal.glowstone,
            gravel: pal.gravel,
            chest: pal.chest,
            spawner: pal.spawner,
            obsidian: pal.obsidian,
            crying_obsidian: pal.crying_obsidian,
            gold_block: pal.gold_block,
            // Not yet in WorldgenPalette: nearest resolved stand-ins
            // (documented in the field docs above).
            bone_block: pal.basalt,
            nether_wart: pal.crimson_nylium,
            magma_block: pal.blackstone,
            polished_blackstone_bricks: pal.blackstone,
            polished_blackstone: pal.blackstone,
            biomes: pal.biomes,
        }
    }
}

/// Nether structure kinds placed by this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetherStructureKind {
    Fortress,
    Bastion,
    Fossil,
    RuinedPortal,
}

/// The four bastion-remnant start-pool variants (discriminated by
/// [`bastion_variant_for_start`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BastionVariant {
    Units,
    HoglinStable,
    Treasure,
    Bridge,
}

struct NetherPlacement {
    kind: NetherStructureKind,
    spacing: i32,
    separation: i32,
    salt: u64,
    /// How many chunks away a start may sit yet still touch this chunk.
    radius: i32,
}

// Fortress spacing/salt keep the pre-Wave-20 placeholder grid so seeded
// fortress regions did not move; the other sets use distinct salts on
// vanilla-shaped grids (fossil is a spacing-1-style frequent set in
// vanilla — 15/4 keeps it findable in soul-sand valleys without
// stamping a fossil into every generated valley chunk).
const NETHER_PLACEMENTS: &[NetherPlacement] = &[
    NetherPlacement {
        kind: NetherStructureKind::Fortress,
        spacing: 27,
        separation: 4,
        salt: 30084232,
        radius: 4,
    },
    NetherPlacement {
        kind: NetherStructureKind::Bastion,
        spacing: 33,
        separation: 8,
        salt: 30084233,
        radius: 3,
    },
    NetherPlacement {
        kind: NetherStructureKind::RuinedPortal,
        spacing: 40,
        separation: 15,
        salt: 34222642,
        radius: 2,
    },
    NetherPlacement {
        kind: NetherStructureKind::Fossil,
        spacing: 15,
        separation: 4,
        salt: 14357397,
        radius: 3,
    },
];

fn nether_placement(kind: NetherStructureKind) -> &'static NetherPlacement {
    NETHER_PLACEMENTS
        .iter()
        .find(|p| p.kind == kind)
        .expect("placement table covers every kind")
}

/// Pure start chunk for one region of `kind`'s grid.
#[must_use]
pub fn nether_structure_start_for_region(
    seed: i64,
    kind: NetherStructureKind,
    rx: i32,
    rz: i32,
) -> (i32, i32) {
    let p = nether_placement(kind);
    region_structure_chunk(seed, rx, rz, p.spacing, p.separation, p.salt)
}

/// Per-start positional stream: every layout choice of a structure is
/// drawn from here, so a start's shape is a pure function of
/// `(seed, start_chunk)`.
fn nether_start_rng(seed: i64, kind_salt: u64, scx: i32, scz: i32) -> Xoroshiro128PlusPlus {
    Xoroshiro128PlusPlus::from_seed(seed ^ kind_salt.wrapping_mul(0x9E37_79B9_7F4A_7C15) as i64)
        .fork_positional(scx, 17_171, scz)
}

/// World anchor `(x, z, base_y)` inside the start chunk (4..12 local).
fn nether_anchor(seed: i64, kind: NetherStructureKind, scx: i32, scz: i32) -> (i32, i32, i32) {
    let p = nether_placement(kind);
    let mut rng = nether_start_rng(seed, p.salt, scx, scz);
    let wx = scx * 16 + 4 + rng.next_int_bounded(9) as i32;
    let wz = scz * 16 + 4 + rng.next_int_bounded(9) as i32;
    let base_y = 56 + rng.next_int_bounded(13) as i32;
    (wx, wz, base_y)
}

/// Bastion variant for a start: pure function of `(seed, start_chunk)`.
#[must_use]
pub fn bastion_variant_for_start(seed: i64, scx: i32, scz: i32) -> BastionVariant {
    let mut rng = nether_start_rng(seed, 30084233, scx, scz);
    // Consume the anchor draws first so variant is not correlated with them.
    let _ = rng.next_int_bounded(9);
    let _ = rng.next_int_bounded(9);
    let _ = rng.next_int_bounded(13);
    match rng.next_int_bounded(4) {
        0 => BastionVariant::Units,
        1 => BastionVariant::HoglinStable,
        2 => BastionVariant::Treasure,
        _ => BastionVariant::Bridge,
    }
}

/// Clipped world-space block write into the chunk being generated.
fn set_world_nether(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    wy: i32,
    wz: i32,
    block: u16,
) {
    let lx = wx - cx * 16;
    let lz = wz - cz * 16;
    if (0..16).contains(&lx) && (0..16).contains(&lz) && (-64..320).contains(&wy) {
        col.set_block(lx as usize, wy, lz as usize, block);
    }
}

/// Axis mapping for a structure laid along `u` with cross-axis `v`.
#[derive(Clone, Copy)]
struct Axis(bool);
impl Axis {
    fn pt(self, ax: i32, az: i32, u: i32, v: i32) -> (i32, i32) {
        if self.0 {
            (ax + u, az + v)
        } else {
            (ax + v, az + u)
        }
    }
    fn from_rng(rng: &mut Xoroshiro128PlusPlus) -> Self {
        Axis(rng.next_int_bounded(2) == 0)
    }
}

#[allow(clippy::too_many_arguments)]
fn box_nether(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    axis: Axis,
    ax: i32,
    az: i32,
    u0: i32,
    u1: i32,
    v0: i32,
    v1: i32,
    y: i32,
    block: u16,
) {
    for u in u0..=u1 {
        for v in v0..=v1 {
            let (wx, wz) = axis.pt(ax, az, u, v);
            set_world_nether(col, cx, cz, wx, y, wz, block);
        }
    }
}

/// Hollow box room: floor at `y0`, walls `y0+1..=y1-1`, roof at `y1`,
/// interior cleared to air. Returns nothing; callers add furniture.
#[allow(clippy::too_many_arguments)]
fn room_nether(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    axis: Axis,
    ax: i32,
    az: i32,
    u0: i32,
    u1: i32,
    v0: i32,
    v1: i32,
    y0: i32,
    y1: i32,
    wall: u16,
    floor: u16,
    roof: u16,
    air: u16,
) {
    box_nether(col, cx, cz, axis, ax, az, u0, u1, v0, v1, y0, floor);
    box_nether(col, cx, cz, axis, ax, az, u0, u1, v0, v1, y1, roof);
    for y in (y0 + 1)..y1 {
        for u in u0..=u1 {
            for v in v0..=v1 {
                if u == u0 || u == u1 || v == v0 || v == v1 {
                    let (wx, wz) = axis.pt(ax, az, u, v);
                    set_world_nether(col, cx, cz, wx, y, wz, wall);
                } else {
                    let (wx, wz) = axis.pt(ax, az, u, v);
                    set_world_nether(col, cx, cz, wx, y, wz, air);
                }
            }
        }
    }
}

/// Fortress: bridge corridor along an axis with an intersection hall,
/// a blaze-spawner end room, a nether-wart farm side room, corner
/// stair towers and loot chests. Spans ~49 blocks along its axis.
fn build_fortress(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    seed: i64,
    scx: i32,
    scz: i32,
    palette: &NetherBlockPalette,
) {
    let (ax, az, base) = nether_anchor(seed, NetherStructureKind::Fortress, scx, scz);
    let mut rng = nether_start_rng(seed, 30084232, scx, scz);
    let _ = (
        rng.next_int_bounded(9),
        rng.next_int_bounded(9),
        rng.next_int_bounded(13),
    );
    let axis = Axis::from_rng(&mut rng);
    let b = palette.nether_bricks;
    // Main corridor floor + supports reaching down.
    box_nether(col, cx, cz, axis, ax, az, -10, 38, -2, 2, base, b);
    for u in (-8..=36).step_by(8) {
        box_nether(col, cx, cz, axis, ax, az, u, u + 1, -1, 1, base - 1, b);
        box_nether(col, cx, cz, axis, ax, az, u, u + 1, -1, 1, base - 2, b);
    }
    // Corridor walls/roof with window gaps, interior cleared.
    room_nether(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        -10,
        38,
        -2,
        2,
        base,
        base + 4,
        b,
        b,
        b,
        palette.air,
    );
    for u in (-6..=34).step_by(4) {
        for v in [-2, 2] {
            let (wx, wz) = axis.pt(ax, az, u, v);
            set_world_nether(col, cx, cz, wx, base + 2, wz, palette.air);
        }
    }
    // Intersection hall (wider, taller) at u 12..20.
    room_nether(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        12,
        20,
        -4,
        4,
        base,
        base + 5,
        b,
        b,
        b,
        palette.air,
    );
    // Blaze spawner room at the far end, replacing corridor segment.
    room_nether(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        24,
        33,
        -4,
        4,
        base,
        base + 5,
        b,
        b,
        b,
        palette.air,
    );
    let (sx, sz) = axis.pt(ax, az, 28, 0);
    set_world_nether(col, cx, cz, sx, base + 1, sz, b);
    set_world_nether(col, cx, cz, sx, base + 2, sz, palette.spawner);
    // Nether-wart farm side room (north side, v -10..-4), soul-sand beds.
    room_nether(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        2,
        11,
        -10,
        -3,
        base,
        base + 4,
        b,
        b,
        b,
        palette.air,
    );
    for u in 3..=10 {
        for v in [-8, -6, -4] {
            let (wx, wz) = axis.pt(ax, az, u, v);
            set_world_nether(col, cx, cz, wx, base + 1, wz, palette.soul_sand);
            set_world_nether(col, cx, cz, wx, base + 2, wz, palette.nether_wart);
        }
    }
    // Door opening from corridor into farm room.
    let (dx, dz) = axis.pt(ax, az, 6, -3);
    set_world_nether(col, cx, cz, dx, base + 1, dz, palette.air);
    set_world_nether(col, cx, cz, dx, base + 2, dz, palette.air);
    // Corner stair towers: solid 5x5 stacks with a top platform.
    for tu in [-8, 32] {
        for dy in 0..9 {
            box_nether(col, cx, cz, axis, ax, az, tu, tu + 4, -6, -2, base + dy, b);
        }
        box_nether(
            col,
            cx,
            cz,
            axis,
            ax,
            az,
            tu - 1,
            tu + 5,
            -7,
            -1,
            base + 9,
            b,
        );
    }
    // Loot chests: hall, blaze room, farm room, corridor end.
    for (u, v, y) in [
        (13, 3, base + 1),
        (25, 3, base + 1),
        (3, -4, base + 1),
        (36, 0, base + 1),
    ] {
        let (wx, wz) = axis.pt(ax, az, u, v);
        set_world_nether(col, cx, cz, wx, y, wz, palette.chest);
    }
}

/// Bastion remnant: blackstone shell whose interior layout differs per
/// [`BastionVariant`] (treasure vault / hoglin pens / barracks / bridge).
fn build_bastion(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    seed: i64,
    scx: i32,
    scz: i32,
    palette: &NetherBlockPalette,
) {
    let (ax, az, base) = nether_anchor(seed, NetherStructureKind::Bastion, scx, scz);
    let mut rng = nether_start_rng(seed, 30084233, scx, scz);
    let _ = (
        rng.next_int_bounded(9),
        rng.next_int_bounded(9),
        rng.next_int_bounded(13),
    );
    let axis = Axis::from_rng(&mut rng);
    let variant = bastion_variant_for_start(seed, scx, scz);
    let wall = palette.polished_blackstone_bricks;
    let floor = palette.blackstone;
    room_nether(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        -11,
        11,
        -8,
        8,
        base,
        base + 7,
        wall,
        floor,
        palette.polished_blackstone,
        palette.air,
    );
    // Crenellated roof rim + corner pillars.
    for u in (-11..=11).step_by(2) {
        for v in [-8, 8] {
            let (wx, wz) = axis.pt(ax, az, u, v);
            set_world_nether(col, cx, cz, wx, base + 8, wz, wall);
        }
    }
    match variant {
        BastionVariant::Treasure => {
            box_nether(
                col,
                cx,
                cz,
                axis,
                ax,
                az,
                -3,
                3,
                -3,
                3,
                base + 1,
                palette.gold_block,
            );
            for u in [-2, 0, 2] {
                let (wx, wz) = axis.pt(ax, az, u, 0);
                set_world_nether(col, cx, cz, wx, base + 2, wz, palette.gold_block);
            }
            for (u, v) in [(-9, 6), (9, 6), (-9, -6), (9, -6)] {
                let (wx, wz) = axis.pt(ax, az, u, v);
                set_world_nether(col, cx, cz, wx, base + 1, wz, palette.chest);
            }
            for u in [-5, 5] {
                let (wx, wz) = axis.pt(ax, az, u, 0);
                set_world_nether(col, cx, cz, wx, base + 1, wz, palette.magma_block);
            }
        }
        BastionVariant::HoglinStable => {
            // Two pens in the east half on soul-sand floors.
            for v in [-6, 0, 6] {
                let (wx, wz) = axis.pt(ax, az, 4, v);
                for dy in 1..=2 {
                    set_world_nether(col, cx, cz, wx, base + dy, wz, wall);
                }
            }
            box_nether(
                col,
                cx,
                cz,
                axis,
                ax,
                az,
                5,
                10,
                -7,
                -1,
                base + 1,
                palette.soul_sand,
            );
            box_nether(
                col,
                cx,
                cz,
                axis,
                ax,
                az,
                5,
                10,
                1,
                7,
                base + 1,
                palette.soul_sand,
            );
            let (wx, wz) = axis.pt(ax, az, -9, 0);
            set_world_nether(col, cx, cz, wx, base + 1, wz, palette.chest);
            let (wx, wz) = axis.pt(ax, az, -9, 6);
            set_world_nether(col, cx, cz, wx, base + 1, wz, palette.gold_block);
        }
        BastionVariant::Units => {
            // Barracks partitions making three cells along the west wall.
            for v in [-3, 3] {
                box_nether(col, cx, cz, axis, ax, az, -10, -4, v, v, base + 3, wall);
            }
            for (u, v) in [(-9, -6), (-9, 0), (-9, 6), (9, 0)] {
                let (wx, wz) = axis.pt(ax, az, u, v);
                set_world_nether(col, cx, cz, wx, base + 1, wz, palette.chest);
            }
            let (wx, wz) = axis.pt(ax, az, 0, 0);
            set_world_nether(col, cx, cz, wx, base + 1, wz, palette.spawner);
        }
        BastionVariant::Bridge => {
            // Causeway eastward out of the shell, low parapets.
            box_nether(col, cx, cz, axis, ax, az, 12, 30, -1, 1, base + 1, floor);
            for u in 12..=30 {
                for v in [-2, 2] {
                    let (wx, wz) = axis.pt(ax, az, u, v);
                    set_world_nether(col, cx, cz, wx, base + 2, wz, wall);
                }
            }
            let (wx, wz) = axis.pt(ax, az, 29, 0);
            set_world_nether(col, cx, cz, wx, base + 2, wz, palette.chest);
            let (wx, wz) = axis.pt(ax, az, -9, 0);
            set_world_nether(col, cx, cz, wx, base + 1, wz, palette.chest);
        }
    }
}

/// Nether fossil: bone-block ribcage arcs along a spine with a skull
/// block at the head end. Gated to soul-sand valleys by the caller.
fn build_fossil(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    seed: i64,
    scx: i32,
    scz: i32,
    palette: &NetherBlockPalette,
) {
    let (ax, az, _) = nether_anchor(seed, NetherStructureKind::Fossil, scx, scz);
    let mut rng = nether_start_rng(seed, 14357397, scx, scz);
    let _ = (
        rng.next_int_bounded(9),
        rng.next_int_bounded(9),
        rng.next_int_bounded(13),
    );
    let axis = Axis::from_rng(&mut rng);
    let base = 34 + rng.next_int_bounded(13) as i32;
    let bone = palette.bone_block;
    let put = |col: &mut ChunkColumn, u: i32, v: i32, dy: i32| {
        let (wx, wz) = axis.pt(ax, az, u, v);
        set_world_nether(col, cx, cz, wx, base + dy, wz, bone);
    };
    // Spine and tapering tail.
    for u in -16..=10 {
        put(col, u, 0, 2);
    }
    for u in -18..=-17 {
        put(col, u, 0, 1);
    }
    // Rib arcs: parabola-ish rungs rising from the ground to the spine.
    for u in [-12, -8, -4, 0, 4, 8] {
        for v in -5i32..=5 {
            let dy = 2 + (5 - v.abs());
            put(col, u, v, dy);
            if v.abs() >= 4 {
                put(col, u, v, 1);
            }
        }
    }
    // Skull: 3x2x3 hollow block at the head end.
    for u in 12..=14 {
        for v in -1..=1 {
            for dy in 1..=3 {
                if dy == 2 && v == 0 && u == 13 {
                    continue;
                }
                put(col, u, v, dy);
            }
        }
    }
    put(col, 13, 0, 0);
    put(col, 14, 0, 0);
}

/// Nether ruined portal: broken obsidian frame fragment on a
/// netherrack mound with crying obsidian and a chest.
fn build_nether_ruined_portal(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    seed: i64,
    scx: i32,
    scz: i32,
    palette: &NetherBlockPalette,
) {
    let (ax, az, base) = nether_anchor(seed, NetherStructureKind::RuinedPortal, scx, scz);
    let mut rng = nether_start_rng(seed, 34222642, scx, scz);
    let _ = (
        rng.next_int_bounded(9),
        rng.next_int_bounded(9),
        rng.next_int_bounded(13),
    );
    let axis = Axis::from_rng(&mut rng);
    // Mound disc.
    for u in -5..=5 {
        for v in -5..=5 {
            if u * u + v * v <= 20 {
                let (wx, wz) = axis.pt(ax, az, u, v);
                set_world_nether(col, cx, cz, wx, base - 1, wz, palette.netherrack);
                set_world_nether(col, cx, cz, wx, base, wz, palette.netherrack);
            }
        }
    }
    // Frame fragment at v=0: sides u=-2 and u=2, top partial, bottom row.
    let frame: [(i32, i32); 12] = [
        (-2, 1),
        (-2, 2),
        (-2, 3),
        (-2, 4),
        (2, 1),
        (2, 2),
        (2, 3),
        (2, 4),
        (-1, 4),
        (0, 0),
        (1, 0),
        (-1, 0),
    ];
    for (i, &(u, dy)) in frame.iter().enumerate() {
        // Deterministic breakage: two cells of the fragment are missing.
        if i == 3 || i == 8 {
            continue;
        }
        let block = if i % 3 == 2 {
            palette.crying_obsidian
        } else {
            palette.obsidian
        };
        let (wx, wz) = axis.pt(ax, az, u, 0);
        set_world_nether(col, cx, cz, wx, base + dy, wz, block);
    }
    // Clear the portal interior.
    for u in -1..=1 {
        for dy in 1..=3 {
            let (wx, wz) = axis.pt(ax, az, u, 0);
            set_world_nether(col, cx, cz, wx, base + dy, wz, palette.air);
        }
    }
    let (wx, wz) = axis.pt(ax, az, 3, 2);
    set_world_nether(col, cx, cz, wx, base + 1, wz, palette.chest);
    let (wx, wz) = axis.pt(ax, az, -3, -2);
    set_world_nether(col, cx, cz, wx, base + 1, wz, palette.crying_obsidian);
}

/// Runs every nether structure pass whose start can touch this chunk.
/// Per chunk this examines O(1) regions per kind (at most 2x2 grids);
/// block writes are clipped to this chunk, so the result is
/// generation-order independent.
fn place_nether_structures(
    generator: &VanillaNetherGenerator,
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    palette: &NetherBlockPalette,
) {
    for p in NETHER_PLACEMENTS {
        let rx0 = (cx - p.radius).div_euclid(p.spacing);
        let rx1 = (cx + p.radius).div_euclid(p.spacing);
        let rz0 = (cz - p.radius).div_euclid(p.spacing);
        let rz1 = (cz + p.radius).div_euclid(p.spacing);
        for rx in rx0..=rx1 {
            for rz in rz0..=rz1 {
                let (scx, scz) =
                    region_structure_chunk(generator.seed, rx, rz, p.spacing, p.separation, p.salt);
                if (scx - cx).abs() > p.radius || (scz - cz).abs() > p.radius {
                    continue;
                }
                match p.kind {
                    NetherStructureKind::Fortress => {
                        build_fortress(col, cx, cz, generator.seed, scx, scz, palette)
                    }
                    NetherStructureKind::Bastion => {
                        build_bastion(col, cx, cz, generator.seed, scx, scz, palette)
                    }
                    NetherStructureKind::RuinedPortal => {
                        build_nether_ruined_portal(col, cx, cz, generator.seed, scx, scz, palette)
                    }
                    NetherStructureKind::Fossil => {
                        let (ax, az, _) = nether_anchor(generator.seed, p.kind, scx, scz);
                        if generator.biome_at(ax, az) == NetherBiome::SoulSandValley {
                            build_fossil(col, cx, cz, generator.seed, scx, scz, palette);
                        }
                    }
                }
            }
        }
    }
}

/// Datapack-resolved data for the Nether terrain path.
#[derive(Debug, Clone)]
struct NetherDatapackData {
    final_density: DensityFunction,
    surface_rule: Option<SurfaceRule>,
    surface_noises: BTreeMap<String, NormalNoise>,
    surface_depth_noise: Option<NormalNoise>,
    surface_depth_random: Xoroshiro128PlusPlus,
    preliminary_surface_level: Option<DensityFunction>,
    default_block: Option<u16>,
    default_fluid: Option<u16>,
    sea_level: i32,
    min_y: i32,
    height: i32,
}

#[derive(Debug, Clone)]
pub struct VanillaNetherGenerator {
    seed: i64,
    terrain: NormalNoise,
    temperature: NormalNoise,
    humidity: NormalNoise,
    ore_noise: NormalNoise,
    datapack: Option<NetherDatapackData>,
}

impl VanillaNetherGenerator {
    #[must_use]
    pub fn new(seed: i64) -> Self {
        let rng = Xoroshiro128PlusPlus::from_seed(seed ^ 0x4E45_5448);
        let fork = |name: &str| rng.fork_with_name(name);
        Self {
            seed,
            terrain: NormalNoise::new(&mut fork("minecraft:nether_terrain"), -6, &[1.0, 1.0, 0.5]),
            temperature: NormalNoise::new(
                &mut fork("minecraft:nether_temperature"),
                -8,
                &[1.0, 1.0],
            ),
            humidity: NormalNoise::new(&mut fork("minecraft:nether_humidity"), -8, &[1.0, 1.0]),
            ore_noise: NormalNoise::new(&mut fork("minecraft:nether_ore_vein_a"), -4, &[1.0, 1.0]),
            datapack: None,
        }
    }

    /// Builds a generator whose terrain comes from the real vanilla
    /// `noise_settings/nether.json` router + material rule.
    ///
    /// Seeding caveat (documented, not hidden): the Nether sets
    /// `legacy_random_source=true`, and the exact legacy noise-seed
    /// derivation is not yet proven, so this path produces correct-shaped
    /// terrain with modern-seeded noise permutations — statistically
    /// vanilla-like, not seed-identical. A black-box fitting sweep over
    /// ~800 candidate legacy derivations (fork/sequential factories,
    /// hash-name variants, positional draws, bounded-draw flavours)
    /// against a seed-42 baseline found no terrain derivation standing
    /// out from chance (best ≈62% vs 46% modern control, far from exact),
    /// so no candidate is adopted; the remaining lead is that RadByte's
    /// `OldBlendedNoise` sampling itself may differ from vanilla in a
    /// sign-changing way, which must be re-derived before reseeding.
    /// Biome spans are likewise still the
    /// heuristic [`Self::biome_at`] thresholds (vanilla spans are hardcoded
    /// in Java, not in the datapack).
    pub fn from_datapack_checked(
        seed: i64,
        pack: &VanillaDatapack,
        provider: &dyn RegistryProvider,
    ) -> Result<Self, String> {
        let settings = pack
            .noise_settings
            .get("nether")
            .ok_or_else(|| "datapack has no 'nether' noise settings".to_string())?;
        // The sized NoiseChunk grid requires a positive height that is a
        // multiple of the 8-block cell height inside the container's
        // -64..320 window; anything else would panic or silently
        // mis-sample, so reject it and let the caller fall back.
        let (min_y, height) = (settings.noise.min_y, settings.noise.height);
        if height <= 0 || height % 8 != 0 || min_y < -64 || min_y + height > 320 {
            return Err(format!(
                "nether noise range {min_y}..{} outside supported bounds",
                min_y + height
            ));
        }
        let final_json = settings
            .noise_router
            .get("final_density")
            .ok_or_else(|| "nether noise router has no 'final_density'".to_string())?;
        let mut resolver = DensityResolver::new(&pack.noises, &pack.density_functions, seed);
        let final_density = resolver
            .resolve(final_json)
            .map_err(|e| format!("cannot resolve nether final_density: {e}"))?;
        let preliminary_surface_level = settings
            .noise_router
            .get("chunk_surface_level")
            .and_then(|json| resolver.resolve(json).ok());

        let factory = Xoroshiro128PlusPlus::from_seed(seed).fork_positional_factory();
        let surface_noises: BTreeMap<String, NormalNoise> = pack
            .noises
            .keys()
            .filter_map(|name| {
                let def = pack.noises.get(name)?;
                let mut rng = factory.fork_with_name(name);
                Some((
                    name.clone(),
                    NormalNoise::new(&mut rng, def.first_octave(), &def.amplitudes()),
                ))
            })
            .collect();

        // A present-but-unresolvable material rule is a datapack error, not
        // a silent degradation to plain netherrack: propagate it so the
        // caller falls back to the heuristic generator. An absent
        // material_rule field legitimately means no rule.
        let surface_rule = match settings.material_rule.as_ref() {
            None => None,
            Some(reference) => {
                let key = if reference.contains(':') {
                    reference.clone()
                } else {
                    format!("minecraft:{reference}")
                };
                let json = pack
                    .material_rules
                    .get(&key)
                    .ok_or_else(|| format!("nether material rule {key} missing from datapack"))?;
                let mut parser = SurfaceRuleParser::new(
                    &pack.material_rules,
                    &pack.material_conditions,
                    provider,
                )
                .with_density_resolver(&mut resolver);
                Some(
                    parser
                        .parse(json)
                        .map_err(|e| format!("cannot parse nether material rule {key}: {e}"))?,
                )
            }
        };

        let surface_depth_noise = {
            let mut rng = super::random::positional_named(seed, "minecraft:surface");
            NormalNoise::new(&mut rng, -6, &[1.0, 1.0, 1.0])
        };

        let mut generator = Self::new(seed);
        generator.datapack = Some(NetherDatapackData {
            final_density,
            surface_rule,
            surface_noises,
            surface_depth_noise: Some(surface_depth_noise),
            surface_depth_random: Xoroshiro128PlusPlus::from_seed(seed).fork_positional_factory(),
            preliminary_surface_level,
            default_block: provider
                .block_by_name(&settings.default_block.name)
                .map(|block| block.default_state),
            default_fluid: provider
                .block_by_name(&settings.default_fluid.name)
                .map(|block| block.default_state),
            sea_level: settings.sea_level,
            min_y: settings.noise.min_y,
            height: settings.noise.height,
        });
        Ok(generator)
    }

    #[must_use]
    pub fn biome_at(&self, wx: i32, wz: i32) -> NetherBiome {
        let t = self
            .temperature
            .sample(f64::from(wx) * 0.15, 0.0, f64::from(wz) * 0.15);
        let h = self
            .humidity
            .sample(f64::from(wx) * 0.15, 0.0, f64::from(wz) * 0.15);
        if t > 0.35 && h < -0.2 {
            NetherBiome::BasaltDeltas
        } else if t > 0.25 {
            NetherBiome::CrimsonForest
        } else if h > 0.25 {
            NetherBiome::WarpedForest
        } else if t < -0.25 {
            NetherBiome::SoulSandValley
        } else {
            NetherBiome::NetherWastes
        }
    }

    #[must_use]
    pub fn generate_chunk(&self, cx: i32, cz: i32, palette: &NetherBlockPalette) -> ChunkColumn {
        if let Some(dp) = &self.datapack {
            return self.generate_chunk_datapack(cx, cz, palette, dp);
        }
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        let base_x = cx * 16;
        let base_z = cz * 16;

        for lx in 0..16 {
            for lz in 0..16 {
                let wx = base_x + (lx as i32);
                let wz = base_z + (lz as i32);
                let biome = self.biome_at(wx, wz);
                col.set_biome_column(lx, lz, palette.biomes.nether(biome));

                for wy in 0..128 {
                    let block = if wy == 0 || wy == 127 {
                        palette.bedrock
                    } else if wy <= 4 || wy >= 123 {
                        let mut cell_rng =
                            Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional(wx, wy, wz);
                        if cell_rng.next_double() < 0.5 {
                            palette.bedrock
                        } else {
                            palette.netherrack
                        }
                    } else {
                        let d = self.terrain.sample(
                            f64::from(wx) * 0.04,
                            f64::from(wy) * 0.08,
                            f64::from(wz) * 0.04,
                        );
                        if d < -0.15 {
                            if wy <= NETHER_LAVA_LEVEL {
                                palette.lava
                            } else {
                                palette.air
                            }
                        } else {
                            let ore = self.ore_noise.sample(
                                f64::from(wx) * 0.2,
                                f64::from(wy) * 0.2,
                                f64::from(wz) * 0.2,
                            );
                            if ore > 0.72 && (8..=22).contains(&wy) {
                                palette.ancient_debris
                            } else if ore > 0.66 {
                                if (wy & 1) == 0 {
                                    palette.nether_quartz_ore
                                } else {
                                    palette.nether_gold_ore
                                }
                            } else {
                                // Bulk fill is plain netherrack; the
                                // biome surface pass
                                // (`decorate_biome_surfaces`) paints the
                                // top blocks (nylium / soul sand / basalt
                                // & blackstone) like vanilla surface rules.
                                palette.netherrack
                            }
                        }
                    };
                    col.set_block_generated(lx, wy, lz, block);
                }
            }
        }

        ensure_lava_baseline(&mut col, self.seed, cx, cz, palette);
        place_nether_ore_veins(&mut col, self.seed, cx, cz, palette);
        self.decorate_biome_surfaces(&mut col, cx, cz, palette);
        place_glowstone_clusters(&mut col, self.seed, cx, cz, palette);

        place_nether_structures(self, &mut col, cx, cz, palette);

        col
    }

    /// Heuristic-path surface pass: paints the top solid block of every
    /// column (and a few blocks below it) with the biome surface block —
    /// nylium in the forests, soul sand in the valley, basalt/blackstone
    /// in the deltas, occasional gravel patches in the wastes — and grows
    /// short basalt columns in basalt deltas. Deterministic per seed:
    /// every choice comes from a chunk-positional stream.
    fn decorate_biome_surfaces(
        &self,
        col: &mut ChunkColumn,
        cx: i32,
        cz: i32,
        palette: &NetherBlockPalette,
    ) {
        let base_x = cx * 16;
        let base_z = cz * 16;
        let mut rng = Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional(cx, 7919, cz);
        for lx in 0..16usize {
            for lz in 0..16usize {
                let wx = base_x + lx as i32;
                let wz = base_z + lz as i32;
                let Some(surface_y) = surface_y_of(col, lx, lz, palette) else {
                    continue;
                };
                // Only paint truly exposed ground (air above), never cave
                // floors under lava lakes or the underside of ceilings.
                if col.get_block(lx, surface_y + 1, lz) != palette.air {
                    continue;
                }
                let biome = self.biome_at(wx, wz);
                let paint = |col: &mut ChunkColumn, y: i32, block: u16| {
                    if y > 4 {
                        col.set_block_generated(lx, y, lz, block);
                    }
                };
                match biome {
                    NetherBiome::CrimsonForest => paint(col, surface_y, palette.crimson_nylium),
                    NetherBiome::WarpedForest => paint(col, surface_y, palette.warped_nylium),
                    NetherBiome::SoulSandValley => {
                        paint(col, surface_y, palette.soul_sand);
                        paint(col, surface_y - 1, palette.soul_sand);
                        paint(col, surface_y - 2, palette.soul_sand);
                    }
                    NetherBiome::BasaltDeltas => {
                        paint(col, surface_y, palette.basalt);
                        paint(col, surface_y - 1, palette.blackstone);
                        paint(col, surface_y - 2, palette.basalt);
                        // Basalt columns rising from the delta floor
                        // (vanilla `basalt_columns` flavour, 1x1 subset).
                        if rng.next_int_bounded(96) == 0 {
                            let height = 3 + rng.next_int_bounded(5) as i32;
                            for dy in 1..=height {
                                let block = if dy % 2 == 0 {
                                    palette.blackstone
                                } else {
                                    palette.basalt
                                };
                                paint(col, surface_y + dy, block);
                            }
                        }
                    }
                    NetherBiome::NetherWastes => {
                        if rng.next_int_bounded(24) == 0 {
                            paint(col, surface_y, palette.gravel);
                        }
                    }
                }
            }
        }
    }

    /// Datapack terrain: `final_density` over `min_y..min_y+height` with the
    /// 4x8 NoiseChunk interpolation (direct refinement near the zero
    /// crossing), solid = settings `default_block` through the material
    /// rule, fluids = settings `default_fluid` at/below sea level. No
    /// aquifer (the Nether settings have none). Surface-context fields the
    /// shipped 26.3 nether rule never reads (`steep`, `water_height`,
    /// temperature) stay at inert constants; secondary depth and the
    /// preliminary surface level are computed like the Overworld path.
    fn generate_chunk_datapack(
        &self,
        cx: i32,
        cz: i32,
        palette: &NetherBlockPalette,
        dp: &NetherDatapackData,
    ) -> ChunkColumn {
        let height = dp.height as usize;
        let noise_chunk =
            NoiseChunk::for_chunk_sized(cx, cz, &dp.final_density, dp.min_y, dp.height, 4, 8);
        let surface_random = Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional_factory();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        let base_x = cx * 16;
        let base_z = cz * 16;
        for lx in 0..16 {
            for lz in 0..16 {
                let wx = base_x + lx as i32;
                let wz = base_z + lz as i32;
                let biome = self.biome_at(wx, wz);
                col.set_biome_column(lx, lz, palette.biomes.nether(biome));
                let biome_name = match biome {
                    NetherBiome::NetherWastes => "minecraft:nether_wastes",
                    NetherBiome::CrimsonForest => "minecraft:crimson_forest",
                    NetherBiome::WarpedForest => "minecraft:warped_forest",
                    NetherBiome::SoulSandValley => "minecraft:soul_sand_valley",
                    NetherBiome::BasaltDeltas => "minecraft:basalt_deltas",
                };

                let mut blocks = vec![palette.air; height];
                let mut solid = vec![false; height];
                for (i, wy) in (dp.min_y..dp.min_y + dp.height).enumerate() {
                    let interpolated = noise_chunk.sample_local(lx, wy, lz);
                    let density = if interpolated.abs() < 0.15 {
                        dp.final_density.compute(wx, wy, wz)
                    } else {
                        interpolated
                    };
                    let default_solid = dp.default_block.unwrap_or(palette.netherrack);
                    let default_fluid = dp.default_fluid.unwrap_or(palette.lava);
                    let (block, is_solid) = if density > 0.0 {
                        (default_solid, true)
                    } else if wy <= dp.sea_level {
                        (default_fluid, false)
                    } else {
                        (palette.air, false)
                    };
                    blocks[i] = block;
                    solid[i] = is_solid;
                }

                let mut stone_depth_above = vec![0_i32; height];
                let mut depth = 0;
                for index in (0..height).rev() {
                    stone_depth_above[index] = depth;
                    depth = if solid[index] { depth + 1 } else { 0 };
                }
                let mut stone_depth_below = vec![0_i32; height];
                depth = 0;
                for index in 0..height {
                    stone_depth_below[index] = depth;
                    depth = if solid[index] { depth + 1 } else { 0 };
                }

                let surface_depth = match &dp.surface_depth_noise {
                    Some(noise) => {
                        let value = noise.sample(f64::from(wx), 0.0, f64::from(wz));
                        let random = dp
                            .surface_depth_random
                            .clone()
                            .fork_positional(wx, 0, wz)
                            .next_float() as f64;
                        (value * 2.75 + 3.0 + random * 0.25).floor() as i32
                    }
                    None => 0,
                };

                let secondary_surface_depth = dp
                    .surface_noises
                    .get("minecraft:surface_secondary")
                    .map_or(0.0, |noise| noise.sample(f64::from(wx), 0.0, f64::from(wz)));
                let min_surface_level = dp
                    .preliminary_surface_level
                    .as_ref()
                    .map_or(0, |df| df.compute(wx, 0, wz).floor() as i32);

                for (index, wy) in (dp.min_y..dp.min_y + dp.height).enumerate() {
                    let block = if solid[index] {
                        let ctx = super::surface::SurfaceContext {
                            x: wx,
                            y: wy,
                            z: wz,
                            surface_depth,
                            stone_depth_above: stone_depth_above[index],
                            stone_depth_below: stone_depth_below[index],
                            secondary_surface_depth,
                            water_height: i32::MIN,
                            min_surface_level,
                            biome: biome_name,
                            // The 26.3 nether rule has no temperature
                            // condition; the value is inert.
                            biome_temperature: 0.5,
                            steep: false,
                            min_y: dp.min_y,
                            height: dp.height,
                            noises: &dp.surface_noises,
                            random_factory: surface_random,
                        };
                        dp.surface_rule
                            .as_ref()
                            .and_then(|rule| rule.apply(&ctx))
                            .unwrap_or_else(|| dp.default_block.unwrap_or(palette.netherrack))
                    } else {
                        blocks[index]
                    };
                    col.set_block_generated(lx, wy, lz, block);
                }
            }
        }
        // Glowstone clusters embed into the ceiling rock on both paths;
        // the replaceable-set guard leaves bedrock/ores (and synthetic
        // all-bedrock datapack fixtures) untouched.
        place_glowstone_clusters(&mut col, self.seed, cx, cz, palette);
        place_nether_ore_veins(&mut col, self.seed, cx, cz, palette);
        // Wave 20: the datapack path runs the same structure pass as
        // the heuristic path (previously it had none).
        place_nether_structures(self, &mut col, cx, cz, palette);
        col
    }
}

/// Highest exposed terrain block in a column: the topmost non-air,
/// non-lava, non-bedrock block with air directly above it, searching
/// below the ceiling band. `None` for lava-lake / void columns.
fn surface_y_of(
    col: &ChunkColumn,
    lx: usize,
    lz: usize,
    palette: &NetherBlockPalette,
) -> Option<i32> {
    (5..=117).rev().find(|&y| {
        let block = col.get_block(lx, y, lz);
        block != palette.air
            && block != palette.lava
            && block != palette.bedrock
            && col.get_block(lx, y + 1, lz) == palette.air
    })
}

/// Guarantees the lava-ocean baseline: the density field only opens
/// below [`NETHER_LAVA_LEVEL`] in some regions, so a chunk with no
/// lava at/below that level deterministically gains a small 3x3 lake
/// (floor at Y 28, surface at Y 31) at a chunk-seeded position.
/// Chunks that already have lava are untouched.
fn ensure_lava_baseline(
    col: &mut ChunkColumn,
    seed: i64,
    cx: i32,
    cz: i32,
    palette: &NetherBlockPalette,
) {
    if palette.lava == palette.air {
        return;
    }
    let has_lava = (6..=NETHER_LAVA_LEVEL).any(|y| {
        (0..16usize)
            .flat_map(|z| (0..16usize).map(move |x| (x, z)))
            .any(|(x, z)| col.get_block(x, y, z) == palette.lava)
    });
    if has_lava {
        return;
    }
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed).fork_positional(cx, 31_317, cz);
    let center_lx = 4 + rng.next_int_bounded(8) as i32;
    let center_lz = 4 + rng.next_int_bounded(8) as i32;
    for dx in -1..=1i32 {
        for dz in -1..=1i32 {
            if dx != 0 && dz != 0 && rng.next_int_bounded(2) == 0 {
                continue;
            }
            let (lx, lz) = ((center_lx + dx) as usize, (center_lz + dz) as usize);
            if col.get_block(lx, 28, lz) != palette.bedrock {
                col.set_block_generated(lx, 28, lz, palette.netherrack);
            }
            for y in 29..=NETHER_LAVA_LEVEL {
                if col.get_block(lx, y, lz) != palette.bedrock {
                    col.set_block_generated(lx, y, lz, palette.lava);
                }
            }
        }
    }
}

/// Scatters deterministic nether ore veins (quartz, gold, ancient
/// debris) through existing netherrack. The in-loop noise thresholds
/// rarely fire (the sampled range seldom reaches them), so veins are
/// placed explicitly: per chunk, a positional stream picks vein
/// anchors and short random-walk blobs, replacing netherrack only —
/// bedrock, fluids and previously placed blocks are never touched.
fn place_nether_ore_veins(
    col: &mut ChunkColumn,
    seed: i64,
    cx: i32,
    cz: i32,
    palette: &NetherBlockPalette,
) {
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed).fork_positional(cx, 57_011, cz);
    // (ore block, vein count, min Y, max Y, max vein size)
    let veins: [(u16, u32, i32, i32, u32); 3] = [
        (palette.nether_quartz_ore, 12, 10, 110, 5),
        (palette.nether_gold_ore, 6, 10, 110, 4),
        (palette.ancient_debris, 2, 8, 22, 2),
    ];
    for (ore, count, min_y, max_y, max_size) in veins {
        if ore == palette.air {
            continue;
        }
        for _ in 0..count {
            let Some((mut x, mut y, mut z)) = (0..40).find_map(|_| {
                let lx = rng.next_int_bounded(16) as usize;
                let lz = rng.next_int_bounded(16) as usize;
                let wy = min_y + rng.next_int_bounded((max_y - min_y + 1) as u32) as i32;
                (col.get_block(lx, wy, lz) == palette.netherrack).then_some((lx, wy, lz))
            }) else {
                continue;
            };
            let size = 1 + rng.next_int_bounded(max_size);
            for _ in 0..size {
                if col.get_block(x, y, z) == palette.netherrack {
                    col.set_block_generated(x, y, z, ore);
                }
                // Random-walk step inside the chunk.
                match rng.next_int_bounded(6) {
                    0 if x > 0 => x -= 1,
                    1 if x < 15 => x += 1,
                    2 if y > min_y => y -= 1,
                    3 if y < max_y => y += 1,
                    4 if z > 0 => z -= 1,
                    5 if z < 15 => z += 1,
                    _ => {}
                }
            }
        }
    }
}

/// Whether `block` is plain nether terrain a glowstone cluster may
/// replace (never bedrock, ores, or fluids).
fn is_cluster_replaceable(block: u16, palette: &NetherBlockPalette) -> bool {
    block == palette.netherrack
        || block == palette.basalt
        || block == palette.blackstone
        || block == palette.soul_sand
        || block == palette.crimson_nylium
        || block == palette.warped_nylium
}

/// Places 2–4 deterministic glowstone clusters per chunk, anchored on
/// ceiling rock between [`GLOWSTONE_MIN_Y`] and [`GLOWSTONE_MAX_Y`]:
/// each cluster replaces a small blob of existing terrain and always
/// protrudes one block into the air below its anchor, so clusters are
/// visible even when the ceiling is thin.
fn place_glowstone_clusters(
    col: &mut ChunkColumn,
    seed: i64,
    cx: i32,
    cz: i32,
    palette: &NetherBlockPalette,
) {
    if palette.glowstone == palette.air {
        return;
    }
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed).fork_positional(cx, 104_729, cz);
    let clusters = 2 + rng.next_int_bounded(3);
    for _ in 0..clusters {
        let lx = 2 + rng.next_int_bounded(12) as usize;
        let lz = 2 + rng.next_int_bounded(12) as usize;
        let Some(anchor_y) = (GLOWSTONE_MIN_Y..=GLOWSTONE_MAX_Y)
            .rev()
            .find(|&y| is_cluster_replaceable(col.get_block(lx, y, lz), palette))
        else {
            continue;
        };
        // Blob: anchor plus orthogonal neighbours at the anchor level and
        // one block below, kept only where terrain already exists.
        let blob = [
            (0, 0, 0),
            (1, 0, 0),
            (-1, 0, 0),
            (0, 0, 1),
            (0, 0, -1),
            (0, -1, 0),
            (1, -1, 0),
            (0, -1, 1),
        ];
        for (dx, dy, dz) in blob {
            let (tx, tz) = (lx as i32 + dx, lz as i32 + dz);
            if !(0..16).contains(&tx) || !(0..16).contains(&tz) {
                continue;
            }
            let ty = anchor_y + dy;
            let current = col.get_block(tx as usize, ty, tz as usize);
            if is_cluster_replaceable(current, palette) {
                col.set_block_generated(tx as usize, ty, tz as usize, palette.glowstone);
            }
        }
        // Guaranteed protruding tip under the anchor.
        let below = col.get_block(lx, anchor_y - 1, lz);
        if below == palette.air {
            col.set_block_generated(lx, anchor_y - 1, lz, palette.glowstone);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_core::test_support::synthetic_26_3_test_provider;
    use serde_json::json;

    /// Constant-density nether pack whose material rule paints every solid
    /// bedrock — a marker that distinguishes rule-on from the netherrack
    /// fallback.
    fn synthetic_pack() -> VanillaDatapack {
        let mut pack = VanillaDatapack::fallback();
        let settings = pack
            .noise_settings
            .get_mut("nether")
            .expect("nether settings");
        settings.noise_router.insert(
            "final_density".to_owned(),
            json!({"type": "minecraft:constant", "argument": 1.0}),
        );
        settings.material_rule = Some("minecraft:nether".to_owned());
        pack.material_rules.insert(
            "minecraft:nether".to_owned(),
            json!({"type": "minecraft:block", "result_state": "minecraft:bedrock"}),
        );
        pack
    }

    #[test]
    fn datapack_rule_marks_every_solid_bedrock() {
        let provider = synthetic_26_3_test_provider();
        let bedrock = provider
            .block_by_name("minecraft:bedrock")
            .expect("synthetic bedrock")
            .default_state;
        let generator =
            VanillaNetherGenerator::from_datapack_checked(5, &synthetic_pack(), &provider)
                .expect("resolved datapack nether generator");
        let palette = NetherBlockPalette::default();
        let col = generator.generate_chunk(0, 0, &palette);
        assert_eq!(col.get_block(0, 64, 0), bedrock);
        assert_eq!(col.get_block(8, 10, 8), bedrock);
        assert_ne!(bedrock, palette.netherrack);
    }

    #[test]
    fn datapack_grid_validation_rejects_bad_heights() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.noise_settings
            .get_mut("nether")
            .expect("nether settings")
            .noise
            .height = 4;
        assert!(VanillaNetherGenerator::from_datapack_checked(5, &pack, &provider).is_err());
    }

    fn chunk_hash(col: &ChunkColumn) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for y in -64..320 {
            for z in 0..16usize {
                for x in 0..16usize {
                    h ^= u64::from(col.get_block(x, y, z));
                    h = h.wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
        }
        h
    }

    fn count_block(col: &ChunkColumn, want: u16) -> usize {
        (0..128)
            .flat_map(|y| (0..16usize).flat_map(move |z| (0..16usize).map(move |x| (x, y, z))))
            .filter(|&(x, y, z)| col.get_block(x, y, z) == want)
            .count()
    }

    #[test]
    fn nether_generation_is_deterministic_per_seed() {
        let palette = NetherBlockPalette::default();
        let a = VanillaNetherGenerator::new(42).generate_chunk(3, -2, &palette);
        let b = VanillaNetherGenerator::new(42).generate_chunk(3, -2, &palette);
        let c = VanillaNetherGenerator::new(43).generate_chunk(3, -2, &palette);
        assert_eq!(chunk_hash(&a), chunk_hash(&b));
        assert_ne!(chunk_hash(&a), chunk_hash(&c));
    }

    #[test]
    fn nether_generation_has_lava_ocean_glowstone_and_ores() {
        let palette = NetherBlockPalette::default();
        let generator = VanillaNetherGenerator::new(42);
        let (mut lava, mut glow, mut quartz, mut debris) = (0, 0, 0, 0);
        for cx in -2..2 {
            for cz in -2..2 {
                let col = generator.generate_chunk(cx, cz, &palette);
                lava += count_block(&col, palette.lava);
                glow += count_block(&col, palette.glowstone);
                quartz += count_block(&col, palette.nether_quartz_ore);
                debris += count_block(&col, palette.ancient_debris);
            }
        }
        assert!(lava > 0, "no lava ocean blocks generated");
        assert!(glow > 0, "no glowstone clusters generated");
        assert!(quartz > 0, "no nether quartz ore generated");
        assert!(debris > 0, "no ancient debris generated");
    }

    /// Counts `want` over the `(2r+1)x(2r+1)` neighbourhood of a chunk.
    fn neighbourhood_count(
        generator: &VanillaNetherGenerator,
        palette: &NetherBlockPalette,
        scx: i32,
        scz: i32,
        r: i32,
        want: u16,
    ) -> usize {
        let mut total = 0;
        for cx in scx - r..=scx + r {
            for cz in scz - r..=scz + r {
                total += count_block(&generator.generate_chunk(cx, cz, palette), want);
            }
        }
        total
    }

    #[test]
    fn fortress_start_generates_corridor_spawner_wart_and_chests() {
        let palette = NetherBlockPalette::default();
        let generator = VanillaNetherGenerator::new(42);
        let (scx, scz) = nether_structure_start_for_region(42, NetherStructureKind::Fortress, 0, 0);
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.nether_bricks) > 200,
            "fortress brickwork too sparse"
        );
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.spawner) >= 1,
            "blaze spawner room missing"
        );
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.nether_wart) >= 1,
            "nether wart farm missing"
        );
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.chest) >= 1,
            "fortress loot chest missing"
        );
    }

    #[test]
    fn bastion_all_four_variants_generate_shell_and_chest() {
        let palette = NetherBlockPalette::default();
        let generator = VanillaNetherGenerator::new(42);
        let mut seen = [false; 4];
        let mut remaining = 4;
        'outer: for rx in -12..12 {
            for rz in -12..12 {
                let (scx, scz) =
                    nether_structure_start_for_region(42, NetherStructureKind::Bastion, rx, rz);
                let idx = match bastion_variant_for_start(42, scx, scz) {
                    BastionVariant::Units => 0,
                    BastionVariant::HoglinStable => 1,
                    BastionVariant::Treasure => 2,
                    BastionVariant::Bridge => 3,
                };
                if seen[idx] {
                    continue;
                }
                seen[idx] = true;
                remaining -= 1;
                assert!(
                    neighbourhood_count(
                        &generator,
                        &palette,
                        scx,
                        scz,
                        2,
                        palette.polished_blackstone_bricks
                    ) > 50,
                    "bastion shell missing for variant {idx}"
                );
                assert!(
                    neighbourhood_count(&generator, &palette, scx, scz, 2, palette.chest) >= 1,
                    "bastion chest missing for variant {idx}"
                );
                if remaining == 0 {
                    break 'outer;
                }
            }
        }
        assert_eq!(
            remaining, 0,
            "not all four bastion variants found in region sweep: {seen:?}"
        );
    }

    #[test]
    fn fossil_generates_bone_blocks_in_soul_sand_valley() {
        let palette = NetherBlockPalette::default();
        let generator = VanillaNetherGenerator::new(42);
        let mut found = None;
        'outer: for rx in -20..20 {
            for rz in -20..20 {
                let (scx, scz) =
                    nether_structure_start_for_region(42, NetherStructureKind::Fossil, rx, rz);
                let (ax, az, _) = nether_anchor(42, NetherStructureKind::Fossil, scx, scz);
                if generator.biome_at(ax, az) == NetherBiome::SoulSandValley {
                    found = Some((scx, scz));
                    break 'outer;
                }
            }
        }
        let (scx, scz) = found.expect("no soul-sand-valley fossil start in sweep");
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.bone_block) > 10,
            "fossil bone blocks missing"
        );
    }

    #[test]
    fn nether_ruined_portal_generates_broken_frame_and_chest() {
        let palette = NetherBlockPalette::default();
        let generator = VanillaNetherGenerator::new(42);
        let (scx, scz) =
            nether_structure_start_for_region(42, NetherStructureKind::RuinedPortal, 0, 0);
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 1, palette.obsidian) >= 3,
            "ruined portal obsidian missing"
        );
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 1, palette.crying_obsidian) >= 1,
            "crying obsidian missing"
        );
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 1, palette.chest) >= 1,
            "ruined portal chest missing"
        );
    }

    #[test]
    fn nether_structure_chunks_are_order_independent_and_deterministic() {
        let palette = NetherBlockPalette::default();
        let generator = VanillaNetherGenerator::new(42);
        let (scx, scz) = nether_structure_start_for_region(42, NetherStructureKind::Fortress, 0, 0);
        let mut forward = Vec::new();
        for cx in scx - 1..=scx + 1 {
            for cz in scz - 1..=scz + 1 {
                forward.push((
                    (cx, cz),
                    chunk_hash(&generator.generate_chunk(cx, cz, &palette)),
                ));
            }
        }
        // Reverse generation order must not change any chunk hash.
        for &(coord, hash) in forward.iter().rev() {
            assert_eq!(
                chunk_hash(&generator.generate_chunk(coord.0, coord.1, &palette)),
                hash,
                "order-dependent chunk {coord:?}"
            );
        }
        // A fresh generator instance reproduces the start chunk hash.
        let fresh = VanillaNetherGenerator::new(42).generate_chunk(scx, scz, &palette);
        assert_eq!(
            chunk_hash(&fresh),
            forward
                .iter()
                .find(|&&(c, _)| c == (scx, scz))
                .map(|&(_, h)| h)
                .unwrap()
        );
    }

    #[test]
    fn datapack_path_runs_nether_structure_pass() {
        // Constant-density all-bedrock pack: no fortress can be at
        // region (0,0) for seed 5 interfering with (0,64,0) unless the
        // structure pass stamps that chunk — assert instead that a
        // fortress start chunk on this path contains nether bricks
        // (placeholders never reached the datapack path before).
        let provider = synthetic_26_3_test_provider();
        let generator =
            VanillaNetherGenerator::from_datapack_checked(42, &synthetic_pack(), &provider)
                .expect("resolved datapack nether generator");
        let palette = NetherBlockPalette::default();
        let (scx, scz) = nether_structure_start_for_region(42, NetherStructureKind::Fortress, 0, 0);
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.nether_bricks) > 200,
            "datapack path has no fortress pass"
        );
    }

    #[test]
    fn missing_material_rule_file_is_an_error_not_silent_netherrack() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.material_rules.remove("minecraft:nether");
        assert!(VanillaNetherGenerator::from_datapack_checked(5, &pack, &provider).is_err());
    }
}
