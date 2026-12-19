//! Vanilla End (`minecraft:the_end`, density `Y = 0..128`) generator.
//!
//! Structures (Wave 20 Agent 2, clean-room per
//! `docs/plans/CLEAN_ROOM_WORLDGEN_SPEC.md` §1.3/§7): code-built End
//! City tower (+ shulker spawner room, loot chest, chorus terraces),
//! End ship variant (dragon-head bow, cabin, elytra frame marker),
//! gateway portal blocks on the r=1100 ring and its outer partner ring
//! (teleport logic: `crate::world::portals`), denser branching chorus
//! trees, and fixed-seed outer-island terrain on both paths.
//! Placement is a pure function of `(seed, start_chunk)`; per chunk only
//! O(1) candidate regions are examined and writes are clipped to the
//! chunk being generated, so generation order cannot affect the result.
//! Chunk generation returns blocks only, so entity materialisation is
//! handed off purely: pillar crystals via [`pillar_crystal_positions`]
//! (spawned as entities by the boss layer when the dragon activates)
//! and the ship elytra via [`end_ship_elytra_position`] plus
//! [`ensure_end_ship_elytra_entity`] (called at End chunk load).

use std::collections::BTreeMap;

use rad_core::registry_provider::RegistryProvider;

use super::datapack::VanillaDatapack;
use super::density::{DensityFunction, EndIslandNoise, NoiseChunk};
use super::density_json::DensityResolver;
use super::noise::NormalNoise;
use super::random::Xoroshiro128PlusPlus;
use super::surface::{SurfaceRule, SurfaceRuleParser};
use crate::world_core::anvil::{ChunkColumn, ChunkSection};
use crate::world_core::worldgen::OVERWORLD_SECTIONS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndBiome {
    TheEnd,
    EndHighlands,
    EndMidlands,
    EndBarrens,
    SmallEndIslands,
}

#[derive(Debug, Clone, Copy)]
pub struct EndBlockPalette {
    pub air: u16,
    pub end_stone: u16,
    pub obsidian: u16,
    pub bedrock: u16,
    pub purpur_block: u16,
    pub chorus_plant: u16,
    /// End portal frame state ID (return-portal ring on the main island).
    pub end_portal_frame: u16,
    /// Structure states added in Wave 20. `from_worldgen` maps the ones
    /// the shared `WorldgenPalette` resolves (chest/spawner) and falls
    /// back to the nearest resolved state for the rest (documented in
    /// [`EndBlockPalette::from_worldgen`]); the `Default` palette
    /// carries a distinct ID for every one.
    pub end_stone_bricks: u16,
    pub purpur_pillar: u16,
    pub chest: u16,
    pub spawner: u16,
    pub shulker_box: u16,
    pub dragon_head: u16,
    /// Item-frame block marking the elytra mount inside an end ship.
    pub item_frame: u16,
    /// Gateway portal block (frame placement only; no teleport here).
    pub end_gateway: u16,
    pub chorus_flower: u16,
    /// Biome registry IDs for the End dimension.
    pub biomes: super::biome_ids::BiomeIds,
}

/// World Y of the flat return-portal frame ring on the main island.
pub const END_PORTAL_FRAME_Y: i32 = 64;
/// Half-size of the return-portal frame ring: the ring is the perimeter
/// of the `(2*END_PORTAL_FRAME_HALF+1)^2` square centred on `(0, 0)`.
pub const END_PORTAL_FRAME_HALF: i32 = 2;

/// The 12 `(x, z)` cells of the return-portal frame ring centred on the
/// world origin, in scan order. Like the vanilla stronghold portal,
/// the four corners of the 5x5 square are *not* frame blocks.
#[must_use]
pub const fn end_portal_frame_cells() -> [(i32, i32); 12] {
    let mut cells = [(0, 0); 12];
    let mut i = 0;
    let mut dx = -END_PORTAL_FRAME_HALF;
    while dx <= END_PORTAL_FRAME_HALF {
        let mut dz = -END_PORTAL_FRAME_HALF;
        while dz <= END_PORTAL_FRAME_HALF {
            let on_perimeter = dx == -END_PORTAL_FRAME_HALF
                || dx == END_PORTAL_FRAME_HALF
                || dz == -END_PORTAL_FRAME_HALF
                || dz == END_PORTAL_FRAME_HALF;
            let corner = (dx == -END_PORTAL_FRAME_HALF || dx == END_PORTAL_FRAME_HALF)
                && (dz == -END_PORTAL_FRAME_HALF || dz == END_PORTAL_FRAME_HALF);
            if on_perimeter && !corner {
                cells[i] = (dx, dz);
                i += 1;
            }
            dz += 1;
        }
        dx += 1;
    }
    cells
}

/// Obsidian pillar layout shared by terrain placement and crystal
/// bookkeeping: `(x, z, top_y)` for the 10 pillars on the radius-43 ring.
#[must_use]
pub fn obsidian_pillars() -> [(i32, i32, i32); 10] {
    let mut pillars = [(0, 0, 0); 10];
    for (i, slot) in pillars.iter_mut().enumerate() {
        let angle = (i as f64 / 10.0) * std::f64::consts::TAU;
        *slot = (
            (43.0 * angle.cos()).round() as i32,
            (43.0 * angle.sin()).round() as i32,
            90,
        );
    }
    pillars
}

/// Block-only end-crystal pedestal positions: one cell above each pillar
/// whose bedrock cap carries a crystal.
///
/// Crystal *entities* cannot be spawned from chunk generation (the
/// generator returns a [`ChunkColumn`] only and entity spawning belongs
/// to the dragon/boss layer), so the bedrock cap at each pillar top is
/// the block-level placeholder and this list is the deterministic
/// hand-off the boss layer materialises entities from (see
/// `BossState::ensure_pillar_crystals` in `gameplay::vehicles_bosses`).
/// Vanilla puts crystals on all but the two tallest pillars; this subset
/// marks every pillar — refine later if pillar heights diverge.
#[must_use]
pub fn pillar_crystal_positions() -> [(i32, i32, i32); 10] {
    let mut positions = [(0, 0, 0); 10];
    for (slot, &(x, z, top_y)) in positions.iter_mut().zip(obsidian_pillars().iter()) {
        *slot = (x, top_y + 2, z);
    }
    positions
}

impl Default for EndBlockPalette {
    fn default() -> Self {
        Self {
            air: 0,
            end_stone: 49,
            obsidian: 35,
            bedrock: 1,
            purpur_block: 50,
            chorus_plant: 51,
            end_portal_frame: 54,
            end_stone_bricks: 60,
            purpur_pillar: 61,
            chest: 62,
            spawner: 63,
            shulker_box: 64,
            dragon_head: 65,
            item_frame: 66,
            end_gateway: 67,
            chorus_flower: 68,
            biomes: super::biome_ids::BiomeIds::default(),
        }
    }
}

impl EndBlockPalette {
    #[must_use]
    pub fn from_worldgen(pal: &crate::world_core::worldgen::WorldgenPalette) -> Self {
        Self {
            air: pal.air,
            end_stone: pal.end_stone,
            obsidian: pal.obsidian,
            bedrock: pal.bedrock,
            purpur_block: pal.purpur_block,
            chorus_plant: pal.chorus_plant,
            end_portal_frame: pal.end_portal_frame,
            // Not yet in WorldgenPalette: nearest resolved stand-ins.
            end_stone_bricks: pal.end_stone,
            purpur_pillar: pal.purpur_block,
            chest: pal.chest,
            spawner: pal.spawner,
            shulker_box: pal.purpur_block,
            dragon_head: pal.purpur_block,
            item_frame: pal.oak_planks,
            end_gateway: pal.end_portal_frame,
            chorus_flower: pal.chorus_plant,
            biomes: pal.biomes,
        }
    }
}

/// End-city placement grid (vanilla-shaped 20/11; salt chosen distinct
/// from the nether fortress grid this module previously borrowed).
pub const END_CITY_SPACING: i32 = 20;
pub const END_CITY_SEPARATION: i32 = 11;
pub const END_CITY_SALT: u64 = 30084232;
/// Chunk radius within which a city start (tower + annex + ship, the
/// ship sitting up to ~36 blocks away) can touch the current chunk.
const END_CITY_RADIUS: i32 = 5;
/// World Y of gateway portal blocks.
pub const END_GATEWAY_Y: i32 = 72;
/// Radius of the gateway ring around the origin island.
pub const END_GATEWAY_RADIUS: i32 = 1100;
/// Vanilla-ish gateway teleport distance (blocks): entering a ring
/// gateway lands this far further out along the same radial direction;
/// entering an outer gateway returns to the main-island ring. Single
/// source for the portals layer's travel math.
pub const END_GATEWAY_TELEPORT_DISTANCE: i32 = 1024;
/// Radius of the outer partner gateway ring.
pub const END_GATEWAY_OUTER_RADIUS: i32 = END_GATEWAY_RADIUS + END_GATEWAY_TELEPORT_DISTANCE;

/// Pure End-city start chunk for one region of the city grid.
#[must_use]
pub fn end_city_start_for_region(seed: i64, rx: i32, rz: i32) -> (i32, i32) {
    super::structures::region_structure_chunk(
        seed,
        rx,
        rz,
        END_CITY_SPACING,
        END_CITY_SEPARATION,
        END_CITY_SALT,
    )
}

fn end_city_rng(seed: i64, scx: i32, scz: i32) -> Xoroshiro128PlusPlus {
    Xoroshiro128PlusPlus::from_seed(seed ^ END_CITY_SALT.wrapping_mul(0x9E37_79B9_7F4A_7C15) as i64)
        .fork_positional(scx, 19_991, scz)
}

/// City anchor `(x, z)` inside the start chunk.
fn end_city_anchor(seed: i64, scx: i32, scz: i32) -> (i32, i32) {
    let mut rng = end_city_rng(seed, scx, scz);
    (
        scx * 16 + 4 + rng.next_int_bounded(9) as i32,
        scz * 16 + 4 + rng.next_int_bounded(9) as i32,
    )
}

/// Whether the city at this start carries an end ship (~1/3 of cities).
#[must_use]
pub fn end_city_has_ship(seed: i64, scx: i32, scz: i32) -> bool {
    let mut rng = end_city_rng(seed, scx, scz);
    let _ = (rng.next_int_bounded(9), rng.next_int_bounded(9));
    rng.next_int_bounded(3) == 0
}

/// Ship layout derived from a city start: `(origin_x, origin_z, along_x)`.
/// The ship floats 28..38 blocks from the city anchor in a cardinal
/// direction; `along_x` selects its long-axis orientation.
fn end_ship_layout(seed: i64, scx: i32, scz: i32) -> Option<(i32, i32, bool, i32)> {
    if !end_city_has_ship(seed, scx, scz) {
        return None;
    }
    let (ax, az) = end_city_anchor(seed, scx, scz);
    let mut rng = end_city_rng(seed, scx, scz);
    let _ = (
        rng.next_int_bounded(9),
        rng.next_int_bounded(9),
        rng.next_int_bounded(3),
    );
    let dist = 28 + rng.next_int_bounded(11) as i32;
    let dir = rng.next_int_bounded(4);
    let along_x = rng.next_int_bounded(2) == 0;
    let base_y = 58 + rng.next_int_bounded(7) as i32;
    let (ox, oz) = match dir {
        0 => (ax + dist, az),
        1 => (ax - dist, az),
        2 => (ax, az + dist),
        _ => (ax, az - dist),
    };
    Some((ox, oz, along_x, base_y))
}

/// World position of the end-ship elytra marker (the item-frame block
/// inside the ship cabin): the pure hand-off for whichever layer
/// materialises the elytra item entity, mirroring
/// [`pillar_crystal_positions`]. `None` when this city has no ship.
#[must_use]
pub fn end_ship_elytra_position(seed: i64, scx: i32, scz: i32) -> Option<(i32, i32, i32)> {
    let (ox, oz, along_x, base_y) = end_ship_layout(seed, scx, scz)?;
    // Cabin sits at the stern (u = -8..-4); frame on its inner wall.
    Some(if along_x {
        (ox - 6, base_y + 3, oz)
    } else {
        (ox, base_y + 3, oz - 6)
    })
}

/// The 20 gateway positions on the ring at [`END_GATEWAY_RADIUS`]:
/// `(x, y, z)`. Portal *travel* through these blocks lives in the
/// portals layer (`crate::world::portals::resolve_end_gateway_teleport`);
/// this module only places the blocks (on a bedrock pedestal).
#[must_use]
pub fn end_gateway_positions() -> [(i32, i32, i32); 20] {
    gateway_ring_positions(END_GATEWAY_RADIUS)
}

/// The 20 outer partner gateway positions at [`END_GATEWAY_OUTER_RADIUS`]
/// (same angles as [`end_gateway_positions`]): entering one returns the
/// traveller to the main-island ring.
#[must_use]
pub fn end_outer_gateway_positions() -> [(i32, i32, i32); 20] {
    gateway_ring_positions(END_GATEWAY_OUTER_RADIUS)
}

fn gateway_ring_positions(radius: i32) -> [(i32, i32, i32); 20] {
    let mut out = [(0, 0, 0); 20];
    for (i, slot) in out.iter_mut().enumerate() {
        let a = (i as f64 / 20.0) * std::f64::consts::TAU;
        *slot = (
            (f64::from(radius) * a.cos()).round() as i32,
            END_GATEWAY_Y,
            (f64::from(radius) * a.sin()).round() as i32,
        );
    }
    out
}

/// Elytra hand-off position for an end ship whose elytra frame falls in
/// chunk `(cx, cz)`, if any. Examines only the O(1) city regions whose
/// starts can touch this chunk (same window as `place_end_structures`),
/// so the chunk-load hook stays a bounded pure lookup per End chunk.
#[must_use]
pub fn end_ship_elytra_for_chunk(seed: i64, cx: i32, cz: i32) -> Option<(i32, i32, i32)> {
    let rx0 = (cx - END_CITY_RADIUS).div_euclid(END_CITY_SPACING);
    let rx1 = (cx + END_CITY_RADIUS).div_euclid(END_CITY_SPACING);
    let rz0 = (cz - END_CITY_RADIUS).div_euclid(END_CITY_SPACING);
    let rz1 = (cz + END_CITY_RADIUS).div_euclid(END_CITY_SPACING);
    for rx in rx0..=rx1 {
        for rz in rz0..=rz1 {
            let (scx, scz) = end_city_start_for_region(seed, rx, rz);
            if (scx - cx).abs() > END_CITY_RADIUS || (scz - cz).abs() > END_CITY_RADIUS {
                continue;
            }
            if let Some(pos) = end_ship_elytra_position(seed, scx, scz)
                && pos.0.div_euclid(16) == cx
                && pos.2.div_euclid(16) == cz
            {
                return Some(pos);
            }
        }
    }
    None
}

/// Ensures the (single) end-ship elytra dropped-item entity exists for
/// chunk `(cx, cz)` of an End world seeded `seed`, spawning it at the
/// ship's elytra frame position ([`end_ship_elytra_for_chunk`]).
///
/// Called by the chunk-load path (the hook point chosen in Wave 21:
/// after that chunk's persisted entities are inserted, before any
/// natural spawns in it — see the coordinator TODO). Returns the live
/// elytra entity ID when one is present (spawned now or restored from
/// persistence), or `None` when the chunk has no ship elytra or the
/// once-only guard (below) says it was already materialised.
///
/// Once-only guard (against duplicate respawns on chunk reload): an
/// elytra already counts as materialised when (a) a live elytra item
/// entity sits at the frame position in the End (covers persistence
/// restore — dropped items are saved/loaded with their chunk — and
/// plain reload while the item still lies there), or (b) the chunk is
/// in `EntityManager::session_chunks` (it held entities this session,
/// i.e. the elytra was spawned — and possibly already picked up —
/// earlier in this process). Known limitation (documented): after a
/// restart in which the elytra was picked up *and* saved that way, no
/// on-disk record distinguishes "taken" from "never spawned", so a
/// fresh session could respawn it; fix = a persisted taken-set in
/// `EntityManager` (coordinator TODO, not this module). Pickup itself
/// is the existing dropped-item path (`pickup_delay_ticks = 0`, so the
/// net pickup scan can take it immediately).
pub fn ensure_end_ship_elytra_entity(
    entities: &mut crate::gameplay::entity::EntityManager,
    registries: &crate::registries::Version26_3Registries,
    seed: i64,
    cx: i32,
    cz: i32,
    mut alloc_entity_id: impl FnMut() -> i32,
) -> Option<i32> {
    let pos = end_ship_elytra_for_chunk(seed, cx, cz)?;
    let elytra_item_id = registries.item_by_name("minecraft:elytra")?;
    ensure_elytra_item_entity_at(entities, elytra_item_id, pos, &mut alloc_entity_id)
}

/// Core of [`ensure_end_ship_elytra_entity`] for an already-resolved
/// hand-off position and elytra item ID (resolved by name from the
/// registries by the caller; never hardcoded here). See that function
/// for the once-only guard rules.
pub fn ensure_elytra_item_entity_at(
    entities: &mut crate::gameplay::entity::EntityManager,
    elytra_item_id: i32,
    pos: (i32, i32, i32),
    alloc_entity_id: &mut impl FnMut() -> i32,
) -> Option<i32> {
    use crate::world::worldgen::DimensionId;
    if elytra_item_id <= 0 {
        return None;
    }
    let (px, py, pz) = (
        f64::from(pos.0) + 0.5,
        f64::from(pos.1) + 0.5,
        f64::from(pos.2) + 0.5,
    );
    // (a) Live/persisted elytra item at the frame position.
    if let Some(existing) = entities
        .all_dropped_items()
        .filter(|item| items_match_elytra(item, elytra_item_id, px, py, pz))
        .map(|item| item.entity_id)
        .min()
    {
        return Some(existing);
    }
    // (b) Already materialised this session (taken or despawned since):
    // never spawn a second ship elytra for the same chunk.
    let chunk = (DimensionId::End, cx_of(pos.0), cz_of(pos.2));
    if entities.session_chunks().contains(&chunk) {
        return None;
    }
    // (c) Taken in an earlier session: the persisted one-shot loot set
    // (EntityManager, saved in the entities manifest) records it, so a
    // restart after pickup never respawns the elytra.
    let site = crate::gameplay::entity::LootSiteKey::new(
        DimensionId::End,
        cx_of(pos.0),
        cz_of(pos.2),
        "end_ship_elytra",
    );
    if entities.is_loot_site_taken(&site) {
        return None;
    }
    let entity_id = alloc_entity_id();
    let spawned = entities
        .spawn_dropped_item_in(
            DimensionId::End,
            entity_id,
            [px, py, pz],
            [0.0, 0.0, 0.0],
            rad_core::packet::play::ItemStack {
                count: 1,
                item_id: elytra_item_id,
                components: rad_core::packet::play::ItemComponentPatch::default(),
            },
            0,
        )
        .is_some();
    if spawned {
        entities.tag_one_shot_loot_item(entity_id, site);
        Some(entity_id)
    } else {
        None
    }
}

fn items_match_elytra(
    item: &crate::gameplay::entity::DroppedItemEntity,
    elytra_item_id: i32,
    px: f64,
    py: f64,
    pz: f64,
) -> bool {
    use crate::world::worldgen::DimensionId;
    item.dimension == DimensionId::End
        && item.stack.item_id == elytra_item_id
        && (item.x - px).powi(2) + (item.y - py).powi(2) + (item.z - pz).powi(2) <= 2.25
}

const fn cx_of(block_x: i32) -> i32 {
    block_x.div_euclid(16)
}

const fn cz_of(block_z: i32) -> i32 {
    block_z.div_euclid(16)
}

fn set_world_end(col: &mut ChunkColumn, cx: i32, cz: i32, wx: i32, wy: i32, wz: i32, block: u16) {
    let lx = wx - cx * 16;
    let lz = wz - cz * 16;
    if (0..16).contains(&lx) && (0..16).contains(&lz) && (-64..320).contains(&wy) {
        col.set_block(lx as usize, wy, lz as usize, block);
    }
}

#[derive(Clone, Copy)]
struct EndAxis(bool);
impl EndAxis {
    fn pt(self, ax: i32, az: i32, u: i32, v: i32) -> (i32, i32) {
        if self.0 {
            (ax + u, az + v)
        } else {
            (ax + v, az + u)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn box_end(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    axis: EndAxis,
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
            set_world_end(col, cx, cz, wx, y, wz, block);
        }
    }
}

/// One branching chorus plant at a world column: trunk of `height`
/// chorus-plant blocks, a horizontal branch near the top stepping up
/// once more, and a chorus-flower cap. Writes are clipped to `col`'s
/// chunk via the caller-visible world coordinates passed in.
#[allow(clippy::too_many_arguments)]
fn chorus_tree_at(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    wx: i32,
    surface_y: i32,
    wz: i32,
    palette: &EndBlockPalette,
    rng: &mut Xoroshiro128PlusPlus,
) {
    let height = 3 + rng.next_int_bounded(4) as i32;
    for dy in 1..=height {
        set_world_end(col, cx, cz, wx, surface_y + dy, wz, palette.chorus_plant);
    }
    let (bdx, bdz) = match rng.next_int_bounded(4) {
        0 => (1, 0),
        1 => (-1, 0),
        2 => (0, 1),
        _ => (0, -1),
    };
    set_world_end(
        col,
        cx,
        cz,
        wx + bdx,
        surface_y + height,
        wz + bdz,
        palette.chorus_plant,
    );
    set_world_end(
        col,
        cx,
        cz,
        wx + bdx,
        surface_y + height + 1,
        wz + bdz,
        palette.chorus_flower,
    );
    set_world_end(
        col,
        cx,
        cz,
        wx,
        surface_y + height + 1,
        wz,
        palette.chorus_flower,
    );
}

/// End city: tapered main tower (end-stone-brick walls, purpur pillar
/// corners, window gaps, purpur balconies, loot chest in the top room,
/// chorus terraces), a shulker-spawner annex at its base, and a
/// smaller side tower joined by a bridge.
fn build_end_city(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    seed: i64,
    scx: i32,
    scz: i32,
    palette: &EndBlockPalette,
) {
    let (ax, az) = end_city_anchor(seed, scx, scz);
    let mut rng = end_city_rng(seed, scx, scz);
    let _ = (rng.next_int_bounded(9), rng.next_int_bounded(9));
    let base = 56;
    let axis = EndAxis(true);
    // Foundation platform.
    box_end(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        -6,
        6,
        -6,
        6,
        base,
        palette.end_stone_bricks,
    );
    box_end(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        -6,
        6,
        -6,
        6,
        base - 1,
        palette.end_stone,
    );
    // Main tower: 19 levels, tapering halfway up.
    for level in 0..19i32 {
        let y = base + 1 + level;
        let half: i32 = if level < 10 { 4 } else { 3 };
        for u in -half..=half {
            for v in -half..=half {
                let edge = u.abs() == half || v.abs() == half;
                if !edge {
                    set_world_end(col, cx, cz, ax + u, y, az + v, palette.air);
                    continue;
                }
                // Window gaps on alternating levels.
                let window = level % 4 == 2 && u == 0 && v.abs() == half;
                if window {
                    continue;
                }
                let corner = u.abs() == half && v.abs() == half;
                let block = if corner {
                    palette.purpur_pillar
                } else {
                    palette.end_stone_bricks
                };
                set_world_end(col, cx, cz, ax + u, y, az + v, block);
            }
        }
        // Balcony slabs.
        if level % 6 == 5 {
            box_end(
                col,
                cx,
                cz,
                axis,
                ax,
                az,
                -half,
                half,
                -half,
                half,
                y + 1,
                palette.purpur_block,
            );
        }
    }
    // Crown platform + top-room chest; chorus on the crown corners.
    box_end(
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
        base + 20,
        palette.purpur_block,
    );
    box_end(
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
        base + 21,
        palette.end_stone_bricks,
    );
    set_world_end(col, cx, cz, ax, base + 21, az, palette.chest);
    for (cu, cv) in [(-3, -3), (3, 3)] {
        chorus_tree_at(col, cx, cz, ax + cu, base + 21, az + cv, palette, &mut rng);
    }
    // Shulker spawner annex south of the tower (v 6..12).
    box_end(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        -3,
        3,
        6,
        12,
        base,
        palette.end_stone_bricks,
    );
    box_end(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        -3,
        3,
        6,
        12,
        base + 5,
        palette.purpur_block,
    );
    for y in base + 1..base + 5 {
        for u in -3i32..=3 {
            for v in 6..=12 {
                if u == -3 || u == 3 || v == 6 || v == 12 {
                    let block = if u.abs() == 3 && (v == 6 || v == 12) {
                        palette.purpur_pillar
                    } else {
                        palette.end_stone_bricks
                    };
                    set_world_end(col, cx, cz, ax + u, y, az + v, block);
                } else {
                    set_world_end(col, cx, cz, ax + u, y, az + v, palette.air);
                }
            }
        }
    }
    set_world_end(col, cx, cz, ax, base + 1, az + 9, palette.purpur_pillar);
    set_world_end(col, cx, cz, ax, base + 2, az + 9, palette.spawner);
    for (u, v) in [(-2, 7), (2, 11)] {
        set_world_end(col, cx, cz, ax + u, base + 1, az + v, palette.shulker_box);
    }
    set_world_end(col, cx, cz, ax - 2, base + 1, az + 11, palette.chest);
    // Side tower east (u 12..16), joined by a bridge at base+5.
    for level in 0..12i32 {
        let y = base + 1 + level;
        for u in 12..=16 {
            for v in -2..=2 {
                let edge = u == 12 || u == 16 || v == -2 || v == 2;
                let block = if edge {
                    palette.end_stone_bricks
                } else {
                    palette.air
                };
                set_world_end(col, cx, cz, ax + u, y, az + v, block);
            }
        }
    }
    box_end(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        12,
        16,
        -2,
        2,
        base + 13,
        palette.purpur_block,
    );
    box_end(
        col,
        cx,
        cz,
        axis,
        ax,
        az,
        5,
        11,
        -1,
        1,
        base + 5,
        palette.purpur_block,
    );
    set_world_end(col, cx, cz, ax + 14, base + 13, az, palette.chest);
}

/// End ship floating near its city: tapered purpur hull, deck, stern
/// cabin with loot chest and the elytra item frame, mast, and a
/// dragon head mounted at the bow.
fn build_end_ship(
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    seed: i64,
    scx: i32,
    scz: i32,
    palette: &EndBlockPalette,
) {
    let Some((ox, oz, along_x, base)) = end_ship_layout(seed, scx, scz) else {
        return;
    };
    let axis = EndAxis(along_x);
    // Hull: length u -10..10, width tapering at bow/stern.
    for u in -10i32..=10 {
        let half = if u.abs() <= 6 {
            3
        } else if u.abs() <= 8 {
            2
        } else {
            1
        };
        box_end(
            col,
            cx,
            cz,
            axis,
            ox,
            oz,
            u,
            u,
            -half,
            half,
            base,
            palette.purpur_block,
        );
        box_end(
            col,
            cx,
            cz,
            axis,
            ox,
            oz,
            u,
            u,
            -half,
            half,
            base + 1,
            palette.end_stone_bricks,
        );
        // Hollow the deck interior, keep hull walls.
        for v in -(half - 1)..=(half - 1) {
            let (wx, wz) = axis.pt(ox, oz, u, v);
            set_world_end(col, cx, cz, wx, base + 2, wz, palette.air);
        }
        for v in [-half, half] {
            let (wx, wz) = axis.pt(ox, oz, u, v);
            set_world_end(col, cx, cz, wx, base + 2, wz, palette.end_stone_bricks);
        }
    }
    // Deck walkway.
    box_end(
        col,
        cx,
        cz,
        axis,
        ox,
        oz,
        -4,
        9,
        0,
        0,
        base + 2,
        palette.purpur_block,
    );
    // Stern cabin (u -9..-5): walls, roof, chest, elytra frame.
    for y in base + 2..=base + 5 {
        for u in -9..=-5 {
            for v in -2..=2 {
                let edge = u == -9 || u == -5 || v == -2 || v == 2;
                let block = if edge {
                    palette.purpur_pillar
                } else {
                    palette.air
                };
                let (wx, wz) = axis.pt(ox, oz, u, v);
                set_world_end(col, cx, cz, wx, y, wz, block);
            }
        }
    }
    box_end(
        col,
        cx,
        cz,
        axis,
        ox,
        oz,
        -10,
        -4,
        -3,
        3,
        base + 6,
        palette.purpur_block,
    );
    let (wx, wz) = axis.pt(ox, oz, -8, 0);
    set_world_end(col, cx, cz, wx, base + 2, wz, palette.chest);
    if let Some((ex, ey, ez)) = end_ship_elytra_position(seed, scx, scz) {
        set_world_end(col, cx, cz, ex, ey, ez, palette.item_frame);
    }
    // Mast amidships + dragon head at the bow (u = 10).
    for dy in 2..=8 {
        let (wx, wz) = axis.pt(ox, oz, 2, 0);
        set_world_end(col, cx, cz, wx, base + dy, wz, palette.purpur_pillar);
    }
    let (wx, wz) = axis.pt(ox, oz, 10, 0);
    set_world_end(col, cx, cz, wx, base + 3, wz, palette.dragon_head);
    set_world_end(col, cx, cz, wx, base + 2, wz, palette.purpur_pillar);
}

/// Places gateway blocks (main ring and outer partner ring, each on a
/// bedrock pedestal) whose position falls in this chunk. Travel logic
/// lives in `crate::world::portals`.
fn place_end_gateways(col: &mut ChunkColumn, cx: i32, cz: i32, palette: &EndBlockPalette) {
    if palette.end_gateway == palette.air {
        return;
    }
    for &(gx, gy, gz) in end_gateway_positions()
        .iter()
        .chain(end_outer_gateway_positions().iter())
    {
        if gx >= cx * 16 && gx < cx * 16 + 16 && gz >= cz * 16 && gz < cz * 16 + 16 {
            set_world_end(col, cx, cz, gx, gy - 1, gz, palette.bedrock);
            set_world_end(col, cx, cz, gx, gy, gz, palette.end_gateway);
        }
    }
}

/// End-city pass for one chunk: examine the O(1) regions whose start
/// can touch this chunk, gate to outer-island highlands/midlands,
/// stamp city (+ ship) clipped to this chunk.
fn place_end_structures(
    generator: &VanillaEndGenerator,
    col: &mut ChunkColumn,
    cx: i32,
    cz: i32,
    palette: &EndBlockPalette,
) {
    let rx0 = (cx - END_CITY_RADIUS).div_euclid(END_CITY_SPACING);
    let rx1 = (cx + END_CITY_RADIUS).div_euclid(END_CITY_SPACING);
    let rz0 = (cz - END_CITY_RADIUS).div_euclid(END_CITY_SPACING);
    let rz1 = (cz + END_CITY_RADIUS).div_euclid(END_CITY_SPACING);
    for rx in rx0..=rx1 {
        for rz in rz0..=rz1 {
            let (scx, scz) = end_city_start_for_region(generator.seed, rx, rz);
            if (scx - cx).abs() > END_CITY_RADIUS || (scz - cz).abs() > END_CITY_RADIUS {
                continue;
            }
            let (ax, az) = end_city_anchor(generator.seed, scx, scz);
            match generator.biome_at(ax, az) {
                EndBiome::EndHighlands | EndBiome::EndMidlands => {}
                _ => continue,
            }
            build_end_city(col, cx, cz, generator.seed, scx, scz, palette);
            build_end_ship(col, cx, cz, generator.seed, scx, scz, palette);
        }
    }
    place_end_gateways(col, cx, cz, palette);
}

/// Datapack-resolved data for the End terrain path.
#[derive(Debug, Clone)]
struct EndDatapackData {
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
pub struct VanillaEndGenerator {
    seed: i64,
    island_noise: NormalNoise,
    /// Fixed-seed outer-island height sampler backing the
    /// `end_outer_islands` density node and the heuristic outer-island fill.
    island_sampler: EndIslandNoise,
    datapack: Option<EndDatapackData>,
}

impl VanillaEndGenerator {
    #[must_use]
    pub fn new(seed: i64) -> Self {
        let rng = Xoroshiro128PlusPlus::from_seed(seed ^ 0x454E_4400);
        let fork = |name: &str| rng.fork_with_name(name);
        Self {
            seed,
            island_noise: NormalNoise::new(&mut fork("minecraft:end_island"), -7, &[1.0, 1.0, 0.5]),
            island_sampler: EndIslandNoise::vanilla(),
            datapack: None,
        }
    }

    /// Builds a generator whose terrain comes from the real vanilla
    /// `noise_settings/end.json` router + material rule (8x4 cells).
    ///
    /// Caveats (documented, not hidden): `legacy_random_source=true` means
    /// noise permutations are modern-seeded until the legacy derivation is
    /// proven (shape-correct, not seed-identical); the `end_outer_islands`
    /// density node is the fixed-seed simplex island sampler in `density.rs`,
    /// so outer islands come from `final_density` itself; biome assignment
    /// stays the heuristic [`Self::biome_at`] (`TheEndBiomeSource` spans are
    /// hardcoded in Java, not in the datapack).
    pub fn from_datapack_checked(
        seed: i64,
        pack: &VanillaDatapack,
        provider: &dyn RegistryProvider,
    ) -> Result<Self, String> {
        let settings = pack
            .noise_settings
            .get("end")
            .ok_or_else(|| "datapack has no 'end' noise settings".to_string())?;
        let (min_y, height) = (settings.noise.min_y, settings.noise.height);
        if height <= 0 || height % 4 != 0 || min_y < -64 || min_y + height > 320 {
            return Err(format!(
                "end noise range {min_y}..{} outside supported bounds",
                min_y + height
            ));
        }
        let final_json = settings
            .noise_router
            .get("final_density")
            .ok_or_else(|| "end noise router has no 'final_density'".to_string())?;
        let mut resolver = DensityResolver::new(&pack.noises, &pack.density_functions, seed);
        let final_density = resolver
            .resolve(final_json)
            .map_err(|e| format!("cannot resolve end final_density: {e}"))?;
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
                    .ok_or_else(|| format!("end material rule {key} missing from datapack"))?;
                let mut parser = SurfaceRuleParser::new(
                    &pack.material_rules,
                    &pack.material_conditions,
                    provider,
                )
                .with_density_resolver(&mut resolver);
                Some(
                    parser
                        .parse(json)
                        .map_err(|e| format!("cannot parse end material rule {key}: {e}"))?,
                )
            }
        };

        let surface_depth_noise = {
            let mut rng = super::random::positional_named(seed, "minecraft:surface");
            NormalNoise::new(&mut rng, -6, &[1.0, 1.0, 1.0])
        };

        let mut generator = Self::new(seed);
        generator.datapack = Some(EndDatapackData {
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
            min_y,
            height,
        });
        Ok(generator)
    }

    #[must_use]
    pub fn biome_at(&self, wx: i32, wz: i32) -> EndBiome {
        let dist_sq = i64::from(wx) * i64::from(wx) + i64::from(wz) * i64::from(wz);
        if dist_sq < 1_000_000 {
            return EndBiome::TheEnd;
        }
        let n = self
            .island_noise
            .sample(f64::from(wx) * 0.02, 0.0, f64::from(wz) * 0.02);
        if n > 0.25 {
            EndBiome::EndHighlands
        } else if n > 0.0 {
            EndBiome::EndMidlands
        } else if n > -0.25 {
            EndBiome::EndBarrens
        } else {
            EndBiome::SmallEndIslands
        }
    }

    #[must_use]
    pub fn generate_chunk(&self, cx: i32, cz: i32, palette: &EndBlockPalette) -> ChunkColumn {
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
                col.set_biome_column(lx, lz, palette.biomes.end(self.biome_at(wx, wz)));
                let dist =
                    ((f64::from(wx) * f64::from(wx)) + (f64::from(wz) * f64::from(wz))).sqrt();

                if dist < 96.0 {
                    let top = (64.0 - dist * 0.22).round() as i32;
                    let bottom = (42.0 + dist * 0.12).round() as i32;
                    for wy in bottom..=top {
                        col.set_block(lx, wy, lz, palette.end_stone);
                    }
                    if dist <= 3.0 {
                        col.set_block(lx, top, lz, palette.bedrock);
                    }
                } else if dist >= 1000.0 {
                    // Fixed-seed outer islands: the same island height
                    // sampler the `end_outer_islands` density node uses,
                    // filled as a bounded slab below each island top.
                    let top = (self.island_sampler.height_value(wx, wz) as i32).min(127);
                    if top > 0 {
                        let bottom = (top - 20).max(0);
                        for wy in bottom..=top {
                            col.set_block(lx, wy, lz, palette.end_stone);
                        }
                    }
                }
            }
        }

        place_obsidian_pillars(&mut col, cx, cz, palette);
        place_end_portal_frame(&mut col, cx, cz, palette);
        place_end_structures(self, &mut col, cx, cz, palette);
        place_chorus(&mut col, self.seed, cx, cz, palette);

        col
    }

    /// Datapack terrain: `final_density` over `min_y..min_y+height` with the
    /// End's 8x4 NoiseChunk interpolation (direct refinement near the zero
    /// crossing), solid = settings `default_block` through the material
    /// rule, fluids = settings `default_fluid` at/below sea level. The
    /// obsidian pillar ring is placed afterwards (approximate fixed
    /// heights, as in the heuristic path).
    fn generate_chunk_datapack(
        &self,
        cx: i32,
        cz: i32,
        palette: &EndBlockPalette,
        dp: &EndDatapackData,
    ) -> ChunkColumn {
        let height = dp.height as usize;
        let noise_chunk =
            NoiseChunk::for_chunk_sized(cx, cz, &dp.final_density, dp.min_y, dp.height, 8, 4);
        let surface_random = Xoroshiro128PlusPlus::from_seed(self.seed).fork_positional_factory();
        let mut col =
            ChunkColumn::from_sections(vec![ChunkSection::Uniform(0); OVERWORLD_SECTIONS]);
        let base_x = cx * 16;
        let base_z = cz * 16;
        let default_solid = dp.default_block.unwrap_or(palette.end_stone);
        let default_fluid = dp.default_fluid.unwrap_or(palette.air);
        for lx in 0..16 {
            for lz in 0..16 {
                let wx = base_x + lx as i32;
                let wz = base_z + lz as i32;
                let biome = self.biome_at(wx, wz);
                col.set_biome_column(lx, lz, palette.biomes.end(biome));
                let biome_name = match biome {
                    EndBiome::TheEnd => "minecraft:the_end",
                    EndBiome::EndHighlands => "minecraft:end_highlands",
                    EndBiome::EndMidlands => "minecraft:end_midlands",
                    EndBiome::EndBarrens => "minecraft:end_barrens",
                    EndBiome::SmallEndIslands => "minecraft:small_end_islands",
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
                            .unwrap_or(default_solid)
                    } else {
                        blocks[index]
                    };
                    col.set_block_generated(lx, wy, lz, block);
                }
            }
        }
        place_obsidian_pillars(&mut col, cx, cz, palette);
        place_end_portal_frame(&mut col, cx, cz, palette);
        place_end_structures(self, &mut col, cx, cz, palette);
        place_chorus(&mut col, self.seed, cx, cz, palette);
        col
    }
}

/// Places the 10 obsidian pillars in a radius-43 ring around (0, 0) where
/// they overlap this chunk, each capped with the bedrock crystal
/// pedestal (see [`pillar_crystal_positions`]). Heights are the
/// heuristic fixed range; vanilla heights vary per pillar.
fn place_obsidian_pillars(col: &mut ChunkColumn, cx: i32, cz: i32, palette: &EndBlockPalette) {
    let base_x = cx * 16;
    let base_z = cz * 16;
    for &(px, pz, top_y) in &obsidian_pillars() {
        if px >= base_x && px < base_x + 16 && pz >= base_z && pz < base_z + 16 {
            let lx = (px - base_x) as usize;
            let lz = (pz - base_z) as usize;
            for wy in 60..top_y {
                col.set_block(lx, wy, lz, palette.obsidian);
            }
            col.set_block(lx, top_y, lz, palette.bedrock);
        }
    }
}

/// Places the flat 5x5 return-portal frame ring centred on world
/// `(0, 0)` at [`END_PORTAL_FRAME_Y`], grounding any floating cells
/// with end stone first.
///
/// Vanilla places the filled End portal in Overworld strongholds and
/// builds the exit fountain in the End only after the dragon dies;
/// this simplified server instead worldgen-places the (inert, eyeless)
/// frame ring on the main island so the return trip has a visible
/// anchor from first generation. The interior stays island terrain —
/// stepping on frames does nothing; filling the ring with eyes via
/// `try_activate_end_portal` is the supported activation path.
fn place_end_portal_frame(col: &mut ChunkColumn, cx: i32, cz: i32, palette: &EndBlockPalette) {
    if palette.end_portal_frame == palette.air {
        return;
    }
    let base_x = cx * 16;
    let base_z = cz * 16;
    for &(wx, wz) in &end_portal_frame_cells() {
        if wx < base_x || wx >= base_x + 16 || wz < base_z || wz >= base_z + 16 {
            continue;
        }
        let lx = (wx - base_x) as usize;
        let lz = (wz - base_z) as usize;
        // Ground floating cells (datapack island tops sit below the
        // frame plane) without overwriting existing solid terrain.
        for y in (END_PORTAL_FRAME_Y - 4)..END_PORTAL_FRAME_Y {
            if col.get_block(lx, y, lz) == palette.air {
                col.set_block(lx, y, lz, palette.end_stone);
            }
        }
        col.set_block(lx, END_PORTAL_FRAME_Y, lz, palette.end_portal_frame);
    }
}

/// Scatters branching chorus trees on outer-island columns (world
/// distance ≥ 900 from origin, beyond the main-island void ring).
/// Densified in Wave 20 (1/28 columns, was 1/128 bare stalks): each
/// plant is a trunk with a stepped branch and chorus-flower caps via
/// [`chorus_tree_at`]. Deterministic per seed via a chunk-positional
/// stream; only grows where the block above the surface is air.
fn place_chorus(col: &mut ChunkColumn, seed: i64, cx: i32, cz: i32, palette: &EndBlockPalette) {
    if palette.chorus_plant == palette.air {
        return;
    }
    let base_x = cx * 16;
    let base_z = cz * 16;
    let mut rng = Xoroshiro128PlusPlus::from_seed(seed).fork_positional(cx, 31_007, cz);
    for lx in 0..16usize {
        for lz in 0..16usize {
            let wx = base_x + lx as i32;
            let wz = base_z + lz as i32;
            let dist_sq = i64::from(wx) * i64::from(wx) + i64::from(wz) * i64::from(wz);
            if dist_sq < 900 * 900 || rng.next_int_bounded(28) != 0 {
                continue;
            }
            let Some(surface_y) = (8..120).rev().find(|&y| {
                col.get_block(lx, y, lz) == palette.end_stone
                    && col.get_block(lx, y + 1, lz) == palette.air
            }) else {
                continue;
            };
            chorus_tree_at(col, cx, cz, wx, surface_y, wz, palette, &mut rng);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_core::test_support::synthetic_26_3_test_provider;
    use serde_json::json;

    fn synthetic_pack() -> VanillaDatapack {
        let mut pack = VanillaDatapack::fallback();
        let settings = pack.noise_settings.get_mut("end").expect("end settings");
        settings.noise_router.insert(
            "final_density".to_owned(),
            json!({"type": "minecraft:constant", "argument": 1.0}),
        );
        settings.material_rule = Some("minecraft:end".to_owned());
        pack.material_rules.insert(
            "minecraft:end".to_owned(),
            json!({"type": "minecraft:block", "result_state": "minecraft:end_stone"}),
        );
        pack
    }

    #[test]
    fn datapack_rule_marks_every_solid_end_stone() {
        let provider = synthetic_26_3_test_provider();
        let end_stone = provider
            .block_by_name("minecraft:end_stone")
            .expect("synthetic end stone")
            .default_state;
        let generator = VanillaEndGenerator::from_datapack_checked(5, &synthetic_pack(), &provider)
            .expect("resolved datapack end generator");
        let palette = EndBlockPalette::default();
        let col = generator.generate_chunk(0, 0, &palette);
        assert_eq!(col.get_block(0, 64, 0), end_stone);
        assert_eq!(col.get_block(8, 10, 8), end_stone);
        assert_ne!(end_stone, palette.end_stone);
    }

    #[test]
    fn datapack_grid_validation_rejects_bad_heights() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.noise_settings
            .get_mut("end")
            .expect("end settings")
            .noise
            .height = 6;
        assert!(VanillaEndGenerator::from_datapack_checked(5, &pack, &provider).is_err());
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

    #[test]
    fn end_generation_is_deterministic_per_seed() {
        let palette = EndBlockPalette::default();
        let a = VanillaEndGenerator::new(42).generate_chunk(70, 0, &palette);
        let b = VanillaEndGenerator::new(42).generate_chunk(70, 0, &palette);
        assert_eq!(chunk_hash(&a), chunk_hash(&b));
    }

    /// Self-golden 3x3 End chunk hashes for seeds 1/42 around chunk (70, 0).
    ///
    /// These values are computed from this implementation, not from a vanilla
    /// world: they catch accidental regressions in the End pipeline but do not
    /// prove vanilla parity (WG-01 known-missing; see `worldgen::KNOWN_MISSING`).
    #[test]
    fn end_3x3_chunk_hashes_are_pinned_self_golden() {
        let palette = EndBlockPalette::default();
        // Rows dz = -1..=1, columns dx = -1..=1 around chunk (70, 0).
        let pinned: [(i64, [u64; 9]); 2] = [
            (
                1,
                [
                    0x85c3_8eda_9cec_55c4,
                    0xd76f_5e7c_72ff_9a04,
                    0x923b_c0a7_d27e_b8d4,
                    0x9229_a52e_800f_0ba1,
                    0x9485_8bea_df2f_e3e5,
                    0x7b2b_42d0_7964_c621,
                    0xa479_522a_4f63_47bf,
                    0x61e1_37ec_f8b4_7417,
                    0xf044_2cb3_8f6b_f271,
                ],
            ),
            (
                42,
                [
                    0x7977_34f6_9a9c_1786,
                    0x3310_0cde_3e3d_8141,
                    0x7ecf_4fac_bd72_d848,
                    0x28cc_c93f_bd54_0dc2,
                    0xa3af_d9ea_9721_6ea5,
                    0x7dd7_01e5_e63f_f019,
                    0x3444_ffb3_486e_3659,
                    0xee9d_66d2_7911_0f07,
                    0xaaa2_3e70_75ef_012a,
                ],
            ),
        ];
        for (seed, expected) in pinned {
            let generator = VanillaEndGenerator::new(seed);
            let mut hashes = [0_u64; 9];
            let mut index = 0;
            for dz in -1..=1 {
                for dx in -1..=1 {
                    hashes[index] = chunk_hash(&generator.generate_chunk(70 + dx, dz, &palette));
                    index += 1;
                }
            }
            assert_eq!(hashes, expected, "End 3x3 hash changed for seed {seed}");
        }
    }

    #[test]
    fn end_island_contains_portal_frame_at_expected_offsets() {
        let palette = EndBlockPalette::default();
        let generator = VanillaEndGenerator::new(42);
        // The 5x5 frame ring centred on (0, 0) spans chunks -1..=0 in
        // both axes; every ring cell must land at END_PORTAL_FRAME_Y.
        let mut found = 0usize;
        for &(wx, wz) in &end_portal_frame_cells() {
            let cx = wx.div_euclid(16);
            let cz = wz.div_euclid(16);
            let col = generator.generate_chunk(cx, cz, &palette);
            let lx = wx.rem_euclid(16) as usize;
            let lz = wz.rem_euclid(16) as usize;
            assert_eq!(
                col.get_block(lx, END_PORTAL_FRAME_Y, lz),
                palette.end_portal_frame,
                "missing frame block at world ({wx}, {wz})"
            );
            found += 1;
        }
        assert_eq!(found, 12);
    }

    #[test]
    fn end_pillars_have_bedrock_crystal_caps() {
        let palette = EndBlockPalette::default();
        let generator = VanillaEndGenerator::new(7);
        for &(px, pz, top_y) in &obsidian_pillars() {
            let col = generator.generate_chunk(px.div_euclid(16), pz.div_euclid(16), &palette);
            let lx = px.rem_euclid(16) as usize;
            let lz = pz.rem_euclid(16) as usize;
            assert_eq!(col.get_block(lx, top_y, lz), palette.bedrock);
            assert_eq!(col.get_block(lx, top_y - 1, lz), palette.obsidian);
        }
        // Crystal hand-off positions sit two blocks above each cap.
        for (&(x, y, z), &(_, _, top_y)) in pillar_crystal_positions()
            .iter()
            .zip(obsidian_pillars().iter())
        {
            assert_eq!(y, top_y + 2);
            assert!(x.abs() <= 43 && z.abs() <= 43);
        }
    }

    fn neighbourhood_count(
        generator: &VanillaEndGenerator,
        palette: &EndBlockPalette,
        scx: i32,
        scz: i32,
        r: i32,
        want: u16,
    ) -> usize {
        let mut total = 0;
        for cx in scx - r..=scx + r {
            for cz in scz - r..=scz + r {
                let col = generator.generate_chunk(cx, cz, palette);
                total += (-64..320)
                    .flat_map(|y| {
                        (0..16usize).flat_map(move |z| (0..16usize).map(move |x| (x, y, z)))
                    })
                    .filter(|&(x, y, z)| col.get_block(x, y, z) == want)
                    .count();
            }
        }
        total
    }

    /// First outer-island (highlands/midlands) city start for `seed`.
    fn first_outer_city(generator: &VanillaEndGenerator, seed: i64) -> (i32, i32) {
        for rx in 45..85 {
            for rz in -15..15 {
                let (scx, scz) = end_city_start_for_region(seed, rx, rz);
                let (ax, az) = end_city_anchor(seed, scx, scz);
                if matches!(
                    generator.biome_at(ax, az),
                    EndBiome::EndHighlands | EndBiome::EndMidlands
                ) {
                    return (scx, scz);
                }
            }
        }
        panic!("no outer-island city start in sweep for seed {seed}");
    }

    #[test]
    fn end_city_tower_spawner_room_and_chest_present() {
        let palette = EndBlockPalette::default();
        let generator = VanillaEndGenerator::new(42);
        let (scx, scz) = first_outer_city(&generator, 42);
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.end_stone_bricks) > 100,
            "end city tower absent"
        );
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.purpur_pillar) >= 1,
            "purpur pillars absent"
        );
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.spawner) >= 1,
            "shulker spawner room absent"
        );
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 2, palette.chest) >= 1,
            "end city loot chest absent"
        );
    }

    #[test]
    fn end_ship_has_dragon_head_and_elytra_frame() {
        let palette = EndBlockPalette::default();
        let generator = VanillaEndGenerator::new(42);
        let mut ship = None;
        'outer: for rx in 45..85 {
            for rz in -15..15 {
                let (scx, scz) = end_city_start_for_region(42, rx, rz);
                let (ax, az) = end_city_anchor(42, scx, scz);
                if !matches!(
                    generator.biome_at(ax, az),
                    EndBiome::EndHighlands | EndBiome::EndMidlands
                ) {
                    continue;
                }
                if let Some(pos) = end_ship_elytra_position(42, scx, scz) {
                    ship = Some((scx, scz, pos));
                    break 'outer;
                }
            }
        }
        let (scx, scz, (ex, ey, ez)) = ship.expect("no end ship city in sweep");
        let col = generator.generate_chunk(ex.div_euclid(16), ez.div_euclid(16), &palette);
        assert_eq!(
            col.get_block(ex.rem_euclid(16) as usize, ey, ez.rem_euclid(16) as usize),
            palette.item_frame,
            "elytra frame marker missing at hand-off position"
        );
        assert!(
            neighbourhood_count(
                &generator,
                &palette,
                ex.div_euclid(16),
                ez.div_euclid(16),
                2,
                palette.dragon_head
            ) >= 1,
            "end ship dragon head absent"
        );
        assert!(
            neighbourhood_count(&generator, &palette, scx, scz, 3, palette.purpur_block) >= 1,
            "end ship hull absent"
        );
    }

    #[test]
    fn end_gateway_blocks_placed_on_ring() {
        let palette = EndBlockPalette::default();
        let generator = VanillaEndGenerator::new(42);
        let (gx, gy, gz) = end_gateway_positions()[0];
        let col = generator.generate_chunk(gx.div_euclid(16), gz.div_euclid(16), &palette);
        assert_eq!(
            col.get_block(gx.rem_euclid(16) as usize, gy, gz.rem_euclid(16) as usize),
            palette.end_gateway
        );
        assert_eq!(
            col.get_block(
                gx.rem_euclid(16) as usize,
                gy - 1,
                gz.rem_euclid(16) as usize
            ),
            palette.bedrock
        );
    }

    #[test]
    fn chorus_trees_branch_on_outer_islands() {
        let palette = EndBlockPalette::default();
        let generator = VanillaEndGenerator::new(42);
        // Scan around a known outer-island (highlands/midlands) city
        // anchor, where the island noise is positive by construction.
        let (scx, scz) = first_outer_city(&generator, 42);
        let (mut plants, mut flowers) = (0usize, 0usize);
        for cx in scx - 4..=scx + 4 {
            for cz in scz - 4..=scz + 4 {
                let col = generator.generate_chunk(cx, cz, &palette);
                plants += (-64..320)
                    .flat_map(|y| {
                        (0..16usize).flat_map(move |z| (0..16usize).map(move |x| (x, y, z)))
                    })
                    .filter(|&(x, y, z)| col.get_block(x, y, z) == palette.chorus_plant)
                    .count();
                flowers += (-64..320)
                    .flat_map(|y| {
                        (0..16usize).flat_map(move |z| (0..16usize).map(move |x| (x, y, z)))
                    })
                    .filter(|&(x, y, z)| col.get_block(x, y, z) == palette.chorus_flower)
                    .count();
            }
        }
        assert!(plants > 0, "no chorus plants on outer islands");
        assert!(flowers > 0, "chorus trees lack flower caps");
    }

    #[test]
    fn end_city_chunks_are_order_independent() {
        let palette = EndBlockPalette::default();
        let generator = VanillaEndGenerator::new(42);
        let (scx, scz) = first_outer_city(&generator, 42);
        let fwd = chunk_hash(&generator.generate_chunk(scx, scz, &palette));
        let _ = generator.generate_chunk(scx + 3, scz - 2, &palette);
        let _ = generator.generate_chunk(scx - 2, scz + 3, &palette);
        assert_eq!(
            chunk_hash(&generator.generate_chunk(scx, scz, &palette)),
            fwd
        );
        let fresh = VanillaEndGenerator::new(42).generate_chunk(scx, scz, &palette);
        assert_eq!(chunk_hash(&fresh), fwd);
    }

    /// First column (deterministic scan order) in the outer-island annulus
    /// whose fixed-seed island height exceeds `min_height`.
    fn first_island_column(generator: &VanillaEndGenerator, min_height: i32) -> (i32, i32) {
        for wx in (1024..4096).step_by(32) {
            for wz in (-1024..1024).step_by(32) {
                if generator.island_sampler.height_value(wx, wz) as i32 > min_height {
                    return (wx, wz);
                }
            }
        }
        panic!("no outer island above {min_height} in the scanned annulus");
    }

    #[test]
    fn heuristic_outer_islands_have_terrain_above_y_40() {
        let generator = VanillaEndGenerator::new(42);
        let palette = EndBlockPalette::default();
        let (wx, wz) = first_island_column(&generator, 48);
        let col = generator.generate_chunk(wx.div_euclid(16), wz.div_euclid(16), &palette);
        let mut above_40 = 0usize;
        for lx in 0..16usize {
            for lz in 0..16usize {
                for y in 41..=100 {
                    if col.get_block(lx, y, lz) == palette.end_stone {
                        above_40 += 1;
                    }
                }
            }
        }
        assert!(
            above_40 > 0,
            "heuristic outer islands have no end stone above y=40 near ({wx}, {wz})"
        );
    }
    #[test]
    fn datapack_end_outer_islands_node_lays_island_stone() {
        // Real `end_outer_islands` density node under a Y gradient: outer
        // columns become solid end stone around the island tops instead of
        // relying on a generator-level supplement.
        let provider = synthetic_26_3_test_provider();
        let end_stone = provider
            .block_by_name("minecraft:end_stone")
            .expect("synthetic end stone")
            .default_state;
        let mut pack = VanillaDatapack::fallback();
        let settings = pack.noise_settings.get_mut("end").expect("end settings");
        settings.noise_router.insert(
            "final_density".to_owned(),
            json!({
                "type": "minecraft:min",
                "left": {"type": "minecraft:end_outer_islands"},
                "right": {
                    "type": "minecraft:y_clamped_gradient",
                    "from_y": 0,
                    "to_y": 128,
                    "from_value": 0.5,
                    "to_value": -0.5,
                },
            }),
        );
        settings.material_rule = None;
        let generator = VanillaEndGenerator::from_datapack_checked(42, &pack, &provider)
            .expect("resolved datapack end generator");
        let (wx, wz) = first_island_column(&generator, 48);
        let col = generator.generate_chunk(
            wx.div_euclid(16),
            wz.div_euclid(16),
            &EndBlockPalette::default(),
        );
        let mut above_40 = 0usize;
        for lx in 0..16usize {
            for lz in 0..16usize {
                for y in 41..64 {
                    if col.get_block(lx, y, lz) == end_stone {
                        above_40 += 1;
                    }
                }
            }
        }
        assert!(
            above_40 > 0,
            "end_outer_islands node placed no end stone above y=40 near ({wx}, {wz})"
        );
    }

    // TEMP PROBE (to be refined before final)
    #[test]
    fn probe_end_fixture() {
        use rad_core::registry_provider::{
            BlockRegistryEntry, RegistryTagSet, TagDefinition, VersionMetadata,
        };
        use std::collections::HashMap as StdHashMap;
        use std::sync::Mutex as StdMutex;
        #[derive(Default)]
        struct Inner {
            by_name: StdHashMap<String, BlockRegistryEntry>,
            by_state: StdHashMap<u16, String>,
            next_state: u16,
            biomes: StdHashMap<String, i32>,
            biome_names: Vec<String>,
        }
        struct P {
            inner: StdMutex<Inner>,
        }
        impl P {
            fn entry(&self, name: &str) -> BlockRegistryEntry {
                let mut g = self.inner.lock().unwrap();
                if let Some(e) = g.by_name.get(name) {
                    return e.clone();
                }
                let st = g.next_state;
                g.next_state = g.next_state.saturating_add(1).max(1);
                // first entry gets state 0 like oracle harness; keep simple: if st==1 and by_name empty use 0 handled by init next_state=0 then max? adjust below
                let e = BlockRegistryEntry {
                    block_id: st,
                    name: name.to_owned(),
                    default_state: st,
                    min_state: st,
                    max_state: st,
                };
                g.by_name.insert(name.to_owned(), e.clone());
                g.by_state.insert(st, name.to_owned());
                e
            }
            fn name_of(&self, st: u16) -> String {
                self.inner
                    .lock()
                    .unwrap()
                    .by_state
                    .get(&st)
                    .cloned()
                    .unwrap_or_else(|| format!("state:{st}"))
            }
        }
        impl RegistryProvider for P {
            fn metadata(&self) -> VersionMetadata {
                VersionMetadata {
                    game_version: "26.3".into(),
                    protocol_version: 777,
                    world_data_version: 5023,
                    source: "probe".into(),
                    is_synthetic_fixture: true,
                }
            }
            fn block_by_name(&self, name: &str) -> Option<BlockRegistryEntry> {
                Some(self.entry(name))
            }
            fn block_by_state(&self, state: u16) -> Option<BlockRegistryEntry> {
                let g = self.inner.lock().unwrap();
                g.by_state.get(&state).map(|n| {
                    g.by_name.get(n).cloned().unwrap_or(BlockRegistryEntry {
                        block_id: state,
                        name: n.clone(),
                        default_state: state,
                        min_state: state,
                        max_state: state,
                    })
                })
            }
            fn state_with_properties(&self, state: u16, _p: &[(&str, &str)]) -> Option<u16> {
                Some(state)
            }
            fn item_by_name(&self, _n: &str) -> Option<i32> {
                Some(1)
            }
            fn item_name_by_id(&self, _id: i32) -> Option<&str> {
                None
            }
            fn entity_by_name(&self, _n: &str) -> Option<i32> {
                Some(1)
            }
            fn menu_by_name(&self, _n: &str) -> Option<i32> {
                Some(1)
            }
            fn biome_by_name(&self, name: &str) -> Option<i32> {
                let mut g = self.inner.lock().unwrap();
                if let Some(id) = g.biomes.get(name) {
                    return Some(*id);
                }
                let id = g.biome_names.len() as i32;
                g.biomes.insert(name.to_owned(), id);
                g.biome_names.push(name.to_owned());
                Some(id)
            }
            fn biome_name_by_id(&self, id: i32) -> Option<String> {
                let g = self.inner.lock().unwrap();
                usize::try_from(id)
                    .ok()
                    .and_then(|i| g.biome_names.get(i).cloned())
            }
            fn biome_names(&self) -> Option<Vec<String>> {
                Some(self.inner.lock().unwrap().biome_names.clone())
            }
            fn block_tags(
                &self,
            ) -> Result<Vec<TagDefinition>, rad_core::registry_provider::RegistryProviderError>
            {
                Ok(vec![])
            }
            fn item_tags(
                &self,
            ) -> Result<Vec<TagDefinition>, rad_core::registry_provider::RegistryProviderError>
            {
                Ok(vec![])
            }
            fn core_registry_tags(
                &self,
            ) -> Result<Vec<RegistryTagSet>, rad_core::registry_provider::RegistryProviderError>
            {
                Ok(vec![])
            }
        }
        let provider = P {
            inner: StdMutex::new(Inner::default()),
        };
        // seed air as state 0 to mirror oracle harness first-encounter? explicitly:
        let _air = provider.entry("minecraft:air");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../versions/26.3/server-26.3.jar");
        let world_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/oracle_golden/seed42/world");
        // The DIM1 fixture only contains chunks the vanilla server actually
        // generated near the End spawn; absent coords are skipped rather than
        // treated as failures (this is a diagnostic probe, not a parity gate).
        let read_chunk = |cx: i32, cz: i32, provider: &P| -> Option<ChunkColumn> {
            let payload = crate::world_core::anvil::AnvilRegion::read_subdir_chunk_payload_checked(
                &world_dir,
                "DIM1/region",
                cx,
                cz,
            )
            .ok()
            .flatten()?;
            ChunkColumn::decode_storage_bytes_checked_with(&payload, provider).ok()
        };
        let top = |col: &ChunkColumn, provider: &P, lx: usize, lz: usize| -> (i32, String) {
            for y in (0..128).rev() {
                let s = col.get_block(lx, y, lz);
                let n = provider.name_of(s);
                if n != "minecraft:air" {
                    return (y, n);
                }
            }
            (-1, "air".into())
        };
        for &(cx, cz) in &[
            (0i32, 0i32),
            (3, 3),
            (6, 0),
            (6, 6),
            (10, 10),
            (13, 13),
            (1, 0),
        ] {
            let Some(col) = read_chunk(cx, cz, &provider) else {
                println!("FIXTURE chunk=({cx},{cz}) absent");
                continue;
            };
            let mut counts: StdHashMap<String, usize> = StdHashMap::new();
            for y in 0..128 {
                for z in 0..16usize {
                    for x in 0..16usize {
                        *counts
                            .entry(provider.name_of(col.get_block(x, y, z)))
                            .or_default() += 1;
                    }
                }
            }
            println!("FIXTURE chunk=({cx},{cz}) counts={counts:?}");
            for &(lx, lz) in &[(0usize, 0usize), (8, 8), (15, 15)] {
                println!(
                    "  top at ({},{}) = {:?}",
                    cx * 16 + lx as i32,
                    cz * 16 + lz as i32,
                    top(&col, &provider, lx, lz)
                );
            }
        }
        // axis profile z=0, x=0..224 step 8, and diagonal
        println!("AXIS z=0 fixture tops:");
        for wx in (0..=224).step_by(8) {
            let cx = wx / 16;
            let Some(col) = read_chunk(cx, 0, &provider) else {
                continue;
            };
            println!(
                "  x={wx} top={:?}",
                top(&col, &provider, (wx % 16) as usize, 0)
            );
        }
        println!("AXIS x=0 fixture tops (z step8):");
        for wz in (0..=224).step_by(8) {
            let cz = wz / 16;
            let Some(col) = read_chunk(0, cz, &provider) else {
                continue;
            };
            println!(
                "  z={wz} top={:?}",
                top(&col, &provider, 0, (wz % 16) as usize)
            );
        }
        // our sampler bumps beyond 128
        let sampler = EndIslandNoise::vanilla();
        let mut bumps = Vec::new();
        for wx in 0..224 {
            for wz in 0..224 {
                let d2 = wx * wx + wz * wz;
                if d2 > 128 * 128 {
                    let h = sampler.height_value(wx, wz);
                    if h > 20.0 {
                        bumps.push((h, wx, wz));
                    }
                }
            }
        }
        bumps.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
        println!(
            "SAMPLER bumps dist>128 h>20 count={} top20={:?}",
            bumps.len(),
            &bumps[..bumps.len().min(20)]
        );
        // fixture solid columns dist>128
        let mut solid_far = Vec::new();
        for cz in 0..14 {
            for cx in 0..14 {
                let Some(col) = read_chunk(cx, cz, &provider) else {
                    continue;
                };
                for lz in 0..16usize {
                    for lx in 0..16usize {
                        let wx = cx * 16 + lx as i32;
                        let wz = cz * 16 + lz as i32;
                        if wx * wx + wz * wz > 160 * 160 {
                            let (ty, name) = top(&col, &provider, lx, lz);
                            if ty >= 0 {
                                solid_far.push((ty, wx, wz, name));
                            }
                        }
                    }
                }
            }
        }
        solid_far.sort_by_key(|x| -x.0);
        println!(
            "FIXTURE solid dist>160 count={} top20={:?}",
            solid_far.len(),
            &solid_far[..solid_far.len().min(20)]
        );
        // datapack generator attempt
        println!("jar exists={} path={}", root.exists(), root.display());
        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(&root));
        println!(
            "pack end settings={} density end/islands={:?} end_outer={:?}",
            pack.noise_settings.contains_key("end"),
            pack.density_functions.get("minecraft:end/islands"),
            pack.density_functions.get("minecraft:end_outer_islands")
        );
        match VanillaEndGenerator::from_datapack_checked(42, &pack, &provider) {
            Ok(generator_dp) => {
                let pal = EndBlockPalette::default();
                for &(cx, cz) in &[(0i32, 0i32), (3, 3), (6, 6)] {
                    let col = generator_dp.generate_chunk(cx, cz, &pal);
                    // top non-default-air in generated ids: use pal.air=0
                    let mut tops = Vec::new();
                    for &(lx, lz) in &[(0usize, 0usize), (8, 8), (15, 15)] {
                        let mut t = -1;
                        for y in (0..128).rev() {
                            if col.get_block(lx, y, lz) != pal.air {
                                t = y;
                                break;
                            }
                        }
                        tops.push(t);
                    }
                    println!("DATAPACK(unscaled/current) chunk=({cx},{cz}) tops={tops:?}");
                }
                println!("AXIS z=0 datapack tops:");
                for wx in (0..=128).step_by(16) {
                    let col = generator_dp.generate_chunk(wx / 16, 0, &pal);
                    let mut t = -1;
                    for y in (0..128).rev() {
                        if col.get_block((wx % 16) as usize, y, 0) != pal.air {
                            t = y;
                            break;
                        }
                    }
                    println!("  x={wx} top={t}");
                }
            }
            Err(e) => println!("DATAPACK gen failed: {e}"),
        }
        // heuristic tops
        let heur = VanillaEndGenerator::new(42);
        let pal = EndBlockPalette::default();
        for wx in (0..=128).step_by(16) {
            let col = heur.generate_chunk(wx / 16, 0, &pal);
            let mut t = -1;
            for y in (0..128).rev() {
                if col.get_block((wx % 16) as usize, y, 0) != pal.air {
                    t = y;
                    break;
                }
            }
            println!(
                "HEURISTIC x={wx} z=0 top={t} sampler_h={}",
                sampler.height_value(wx, 0)
            );
        }
    }

    #[test]
    fn missing_material_rule_file_is_an_error_not_silent_fallback() {
        let provider = synthetic_26_3_test_provider();
        let mut pack = synthetic_pack();
        pack.material_rules.remove("minecraft:end");
        assert!(VanillaEndGenerator::from_datapack_checked(5, &pack, &provider).is_err());
    }
}
