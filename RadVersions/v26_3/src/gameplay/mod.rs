//! Gameplay entities, mob AI, and player inventory.

pub mod advancements;
#[allow(missing_docs, dead_code)]
pub mod bosses_and_beacons;
#[allow(missing_docs, dead_code)]
pub mod combat;
pub mod crafting;
#[allow(missing_docs, dead_code)]
pub mod effects_and_projectiles;
pub mod entity;
pub mod inventory;
pub mod loot_functions;
pub mod pathfinding;
#[allow(missing_docs, dead_code)]
pub mod player_lifecycle;
pub mod scoreboard;
pub mod survival;
#[allow(missing_docs, dead_code)]
pub mod vehicles;
pub mod vehicles_bosses;
pub mod villager;
pub mod xp;

/// Clean-room category 3 rows that are only partially implemented.
///
/// Each entry names the row, what now exists, and what is still missing.
/// None of these rows may be reported as complete.
pub const KNOWN_PARTIAL: &[&str] = &[
    "row 3 (pathfinding): pathfinding table tests cover reachability and monotone cost, but per-mob follow-range/door/water attributes and the per-tick global budget call site are not wired in gameplay/**.",
    "row 4 (combat): production call sites for resolve_melee_hit remain; the melee arena integration lives outside gameplay/**.",
    "row 5 (projectiles): production call sites for sweep_tick remain; projectile ticking lives outside gameplay/**.",
    "row 7 (status effects): the per-effect mechanics table test exists, but raid/omen, conduit and hero-of-the-village side effects only surface flags.",
    "row 14 (advancements): the advancement persistence test covers the tracker API boundary, but the full vanilla tree is not loaded (no extracted datapack) and packet/toast wiring is cross-category.",
];
