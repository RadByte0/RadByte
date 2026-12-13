//! Shared voxel AABB collision, movement validation, and fall damage math.
//!
//! Runtime- and storage-agnostic via [`BlockCollisionLookup`], usable by both
//! `RadVersions/v26_3` server validation and future `RadClient` prediction.

use rad_core::registry_provider::RegistryProvider;

use crate::shapes::{BlockBox, VoxelShape, block_collision_shape_with};

/// Read-only block state lookup for collision queries.
pub trait BlockCollisionLookup {
    /// Returns the block state ID at world coordinates `(x, y, z)`.
    fn get_block_state(&mut self, x: i32, y: i32, z: i32) -> u16;
}

/// Axis-aligned bounding box in world coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    /// Minimum X coordinate.
    pub min_x: f64,
    /// Minimum Y coordinate.
    pub min_y: f64,
    /// Minimum Z coordinate.
    pub min_z: f64,
    /// Maximum X coordinate.
    pub max_x: f64,
    /// Maximum Y coordinate.
    pub max_y: f64,
    /// Maximum Z coordinate.
    pub max_z: f64,
}

impl Aabb {
    /// Standard standing player bounding box (`0.6 x 1.8` blocks).
    #[must_use]
    pub const fn from_player(x: f64, y: f64, z: f64) -> Self {
        Self::from_entity(x, y, z, 0.3, 1.8)
    }

    /// Player bounding box with explicit height (e.g. `1.8` standing, `1.5` sneaking, `0.6` swimming).
    #[must_use]
    pub const fn from_player_height(x: f64, y: f64, z: f64, height: f64) -> Self {
        Self::from_entity(x, y, z, 0.3, height)
    }

    /// Generic entity bounding box centered on `(x, z)` with base at `y`.
    #[must_use]
    pub const fn from_entity(x: f64, y: f64, z: f64, half_width: f64, height: f64) -> Self {
        Self {
            min_x: x - half_width,
            min_y: y,
            min_z: z - half_width,
            max_x: x + half_width,
            max_y: y + height,
            max_z: z + half_width,
        }
    }

    /// Returns `true` if this AABB overlaps any solid block via `lookup` using `provider` (clamped at `min_world_y`).
    pub fn intersects_solid_lookup_with<L: BlockCollisionLookup + ?Sized>(
        &self,
        lookup: &mut L,
        min_world_y: i32,
        provider: &dyn RegistryProvider,
    ) -> bool {
        // Small epsilon avoids false positives when standing flush on top of a block.
        // Start one block lower on Y so 1.5-tall blocks (fences/walls/gates) are checked.
        let eps = 1e-4;
        let x0 = (self.min_x + eps).floor() as i32;
        let x1 = (self.max_x - eps).floor() as i32;
        let y0 = ((self.min_y + eps).floor() as i32 - 1).max(min_world_y);
        let y1 = (self.max_y - eps).floor() as i32;
        let z0 = (self.min_z + eps).floor() as i32;
        let z1 = (self.max_z - eps).floor() as i32;

        for by in y0..=y1 {
            for bz in z0..=z1 {
                for bx in x0..=x1 {
                    let state_id = lookup.get_block_state(bx, by, bz);
                    let boxes =
                        block_collision_boxes_with(state_id, provider).unwrap_or(&[BlockBox::FULL]);
                    for shape in boxes {
                        let smin_x = f64::from(bx) + shape.min_x;
                        let smax_x = f64::from(bx) + shape.max_x;
                        let smin_y = f64::from(by) + shape.min_y;
                        let smax_y = f64::from(by) + shape.max_y;
                        let smin_z = f64::from(bz) + shape.min_z;
                        let smax_z = f64::from(bz) + shape.max_z;
                        if (self.min_x + eps) < smax_x
                            && (self.max_x - eps) > smin_x
                            && (self.min_y + eps) < smax_y
                            && (self.max_y - eps) > smin_y
                            && (self.min_z + eps) < smax_z
                            && (self.max_z - eps) > smin_z
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}

/// Returns local collision boxes for `state_id` using a [`RegistryProvider`].
#[must_use]
pub fn block_collision_boxes_with(
    state_id: u16,
    provider: &dyn RegistryProvider,
) -> Option<&'static [BlockBox]> {
    Some(block_collision_shape_with(state_id, provider)?.as_boxes())
}

/// Returns `true` if `state_id` represents a solid collidable block using a [`RegistryProvider`].
#[must_use]
pub fn is_solid_block_with(state_id: u16, provider: &dyn RegistryProvider) -> Option<bool> {
    Some(!matches!(
        block_collision_shape_with(state_id, provider)?,
        VoxelShape::Empty
    ))
}

/// Result of validating a client-reported player movement step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveValidation {
    /// Movement is physically plausible.
    Accepted,
    /// Movement exceeded max single-packet speed/distance or contained non-finite coordinates.
    TooFast,
    /// Destination AABB intersects solid world geometry.
    CollidedWithBlock,
}

fn sweep_clear<L: BlockCollisionLookup + ?Sized>(
    lookup: &mut L,
    min_world_y: i32,
    from: (f64, f64, f64),
    to: (f64, f64, f64),
    steps: usize,
    height: f64,
    provider: &dyn RegistryProvider,
) -> bool {
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let dz = to.2 - from.2;
    (1..=steps).all(|step| {
        let t = step as f64 / steps as f64;
        !Aabb::from_player_height(from.0 + dx * t, from.1 + dy * t, from.2 + dz * t, height)
            .intersects_solid_lookup_with(lookup, min_world_y, provider)
    })
}

/// Sustained speed caps (blocks/sec) preserved from the previous validator
/// bands: survival, flight-capable modes (creative/spectator flight), and
/// spectator noclip. These are deliberately generous (survival walk/sprint
/// is ~4.3/5.6 blocks/sec); the fix below changes *accumulation*, not the
/// bands.
const SPEED_CAP_SURVIVAL: f64 = 12.0;
const SPEED_CAP_FLIGHT: f64 = 22.0;
const SPEED_CAP_NOCLIP: f64 = 120.0;
/// Burst allowance, in seconds of speed-cap travel. Matches the previous
/// `elapsed.clamp(.., 0.5)` upper bound, so a client whose packets were
/// bunched by a sub-second network stall still validates; the refill rate
/// (not the burst size) bounds sustained speed.
const BUDGET_BURST_SECS: f64 = 0.5;
/// One-time burst slack in blocks (the previous per-packet `+ 0.5`). It is
/// part of the bucket capacity now, so it can no longer be re-granted on
/// every packet.
const BUDGET_SLACK_BLOCKS: f64 = 0.5;
/// Survival upward-movement budget: sustained rise rate in blocks/sec and
/// burst size in blocks. A vanilla jump rises ~1.25 blocks in ~0.35s
/// (initial vertical speed ~8.4 blocks/sec) and repeated sprint-jumps,
/// ladders (~2.5 blocks/sec) and swimming up stay under the refill rate;
/// sustained upward flight does not.
const SURVIVAL_UP_REFILL_PER_SEC: f64 = 4.0;
const SURVIVAL_UP_BURST_BLOCKS: f64 = 3.0;
/// Stateless-validator constants (legacy callers without a budget): a small
/// positional epsilon instead of a per-packet time floor, and an
/// instantaneous upward-speed cap (jump peak ~8.4 blocks/sec, plus slack
/// for one tick of knockback/bounce).
const STATELESS_POSITION_EPSILON: f64 = 0.05;
const STATELESS_UP_SPEED: f64 = 10.0;
const STATELESS_UP_SLACK_BLOCKS: f64 = 0.5;

fn speed_cap(allow_flight: bool, noclip: bool) -> f64 {
    if noclip {
        SPEED_CAP_NOCLIP
    } else if allow_flight {
        SPEED_CAP_FLIGHT
    } else {
        SPEED_CAP_SURVIVAL
    }
}

fn sanitized_dt(elapsed_secs: f64) -> f64 {
    if elapsed_secs.is_finite() {
        elapsed_secs.max(0.0)
    } else {
        0.0
    }
}

/// Accumulating movement budget (token bucket) for one player.
///
/// Credit accrues at the speed cap for the player's mode multiplied by
/// wall-clock elapsed since the previous *position* packet, capped at
/// `speed_cap * BUDGET_BURST_SECS + BUDGET_SLACK_BLOCKS`. Because credit is
/// only earned with real elapsed time, sending packets faster than real
/// time cannot amplify the allowance: 100 packets inside one simulated
/// second earn at most one second of credit plus the initial burst.
///
/// The budget is primed full on first use (the pre-existing first-packet
/// allowance). Distance is charged only when a move is fully accepted, so
/// collision- or speed-rejected packets do not consume credit. In
/// survival-ish modes (neither `allow_flight` nor `noclip`) upward movement
/// additionally draws on a separate, slower-refilling vertical budget;
/// flight and noclip modes skip that check entirely.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovementBudget {
    credit: f64,
    vertical_credit: f64,
    primed: bool,
}

impl Default for MovementBudget {
    fn default() -> Self {
        Self::new()
    }
}

impl MovementBudget {
    /// Creates an unprimed budget; the first check primes it full.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            credit: 0.0,
            vertical_credit: 0.0,
            primed: false,
        }
    }

    /// Returns the budget to its unprimed state.
    ///
    /// Callers must not reset this on server snapback/teleport confirmations:
    /// refunding the burst on every forced setback would let a client farm
    /// a fresh burst per rejection cycle. It is meant for flows that start
    /// a genuinely new movement context (e.g. a fresh session).
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Remaining horizontal (total-distance) credit in blocks.
    #[must_use]
    pub const fn credit_blocks(&self) -> f64 {
        self.credit
    }

    /// Remaining survival upward credit in blocks.
    #[must_use]
    pub const fn vertical_credit_blocks(&self) -> f64 {
        self.vertical_credit
    }

    fn refill(&mut self, elapsed_secs: f64, allow_flight: bool, noclip: bool) {
        let speed = speed_cap(allow_flight, noclip);
        let capacity = speed * BUDGET_BURST_SECS + BUDGET_SLACK_BLOCKS;
        if !self.primed {
            self.credit = capacity;
            self.vertical_credit = SURVIVAL_UP_BURST_BLOCKS;
            self.primed = true;
            return;
        }
        let dt = sanitized_dt(elapsed_secs);
        self.credit = (self.credit + speed * dt).min(capacity);
        if allow_flight || noclip {
            self.vertical_credit = SURVIVAL_UP_BURST_BLOCKS;
        } else {
            self.vertical_credit = (self.vertical_credit + SURVIVAL_UP_REFILL_PER_SEC * dt)
                .min(SURVIVAL_UP_BURST_BLOCKS);
        }
    }

    fn allows(&self, dist: f64, dy: f64, allow_flight: bool, noclip: bool) -> bool {
        if dist > self.credit + 1e-9 {
            return false;
        }
        if allow_flight || noclip || dy <= 0.0 {
            return true;
        }
        dy <= self.vertical_credit + 1e-9
    }

    fn commit(&mut self, dist: f64, dy: f64, allow_flight: bool, noclip: bool) {
        self.credit = (self.credit - dist).max(0.0);
        if !(allow_flight || noclip) && dy > 0.0 {
            self.vertical_credit = (self.vertical_credit - dy).max(0.0);
        }
    }
}

/// Validates a player move with explicit `noclip`, `player_height`, and `provider`.
///
/// Stateless (legacy) form: the per-packet step is bounded by
/// `speed_cap * elapsed.clamp(0, 0.5)` plus a small epsilon, with no
/// per-packet time floor, so packet spam cannot amplify speed. It cannot
/// tolerate bunched packets (zero elapsed between ticks of real movement);
/// production server validation should use
/// [`validate_player_move_with_pose_lookup_with_budget`], whose token
/// bucket absorbs bursts without granting a faster sustained rate.
#[allow(clippy::too_many_arguments)]
pub fn validate_player_move_with_pose_lookup_with<L: BlockCollisionLookup + ?Sized>(
    lookup: &mut L,
    min_world_y: i32,
    from: (f64, f64, f64),
    to: (f64, f64, f64),
    elapsed_secs: f64,
    allow_flight: bool,
    noclip: bool,
    player_height: f64,
    provider: &dyn RegistryProvider,
) -> MoveValidation {
    validate_player_move_core(
        lookup,
        min_world_y,
        from,
        to,
        elapsed_secs,
        allow_flight,
        noclip,
        player_height,
        provider,
        None,
    )
}

/// Budget-backed form of [`validate_player_move_with_pose_lookup_with`]:
/// `elapsed_secs` is the wall-clock time since the previous position
/// packet and feeds the caller's [`MovementBudget`], which bounds both
/// sustained speed and (in survival modes) sustained upward movement.
#[allow(clippy::too_many_arguments)]
pub fn validate_player_move_with_pose_lookup_with_budget<L: BlockCollisionLookup + ?Sized>(
    lookup: &mut L,
    min_world_y: i32,
    from: (f64, f64, f64),
    to: (f64, f64, f64),
    elapsed_secs: f64,
    allow_flight: bool,
    noclip: bool,
    player_height: f64,
    provider: &dyn RegistryProvider,
    budget: &mut MovementBudget,
) -> MoveValidation {
    validate_player_move_core(
        lookup,
        min_world_y,
        from,
        to,
        elapsed_secs,
        allow_flight,
        noclip,
        player_height,
        provider,
        Some(budget),
    )
}

#[allow(clippy::too_many_arguments)]
fn validate_player_move_core<L: BlockCollisionLookup + ?Sized>(
    lookup: &mut L,
    min_world_y: i32,
    from: (f64, f64, f64),
    to: (f64, f64, f64),
    elapsed_secs: f64,
    allow_flight: bool,
    noclip: bool,
    player_height: f64,
    provider: &dyn RegistryProvider,
    mut budget: Option<&mut MovementBudget>,
) -> MoveValidation {
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let dz = to.2 - from.2;
    let dist_sq = dx * dx + dy * dy + dz * dz;

    if !dist_sq.is_finite() || !to.0.is_finite() || !to.1.is_finite() || !to.2.is_finite() {
        return MoveValidation::TooFast;
    }
    let dist = dist_sq.sqrt();

    match budget.as_deref_mut() {
        Some(budget) => {
            budget.refill(elapsed_secs, allow_flight, noclip);
            if !budget.allows(dist, dy, allow_flight, noclip) {
                return MoveValidation::TooFast;
            }
        }
        None => {
            let dt = sanitized_dt(elapsed_secs).clamp(0.0, 0.5);
            let max_step = speed_cap(allow_flight, noclip) * dt + STATELESS_POSITION_EPSILON;
            if dist_sq > max_step * max_step {
                return MoveValidation::TooFast;
            }
            if !allow_flight && !noclip && dy > STATELESS_UP_SPEED * dt + STATELESS_UP_SLACK_BLOCKS
            {
                return MoveValidation::TooFast;
            }
        }
    }

    if noclip {
        if let Some(budget) = budget {
            budget.commit(dist, dy, allow_flight, noclip);
        }
        return MoveValidation::Accepted;
    }

    let result = validate_collision_path(lookup, min_world_y, from, to, player_height, provider);
    if result == MoveValidation::Accepted
        && let Some(budget) = budget
    {
        budget.commit(dist, dy, allow_flight, noclip);
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn validate_collision_path<L: BlockCollisionLookup + ?Sized>(
    lookup: &mut L,
    min_world_y: i32,
    from: (f64, f64, f64),
    to: (f64, f64, f64),
    player_height: f64,
    provider: &dyn RegistryProvider,
) -> MoveValidation {
    let dx = to.0 - from.0;
    let dy = to.1 - from.1;
    let dz = to.2 - from.2;
    let dist_sq = dx * dx + dy * dy + dz * dz;

    let current_box = Aabb::from_player_height(from.0, from.1, from.2, player_height);
    let dest_box = Aabb::from_player_height(to.0, to.1, to.2, player_height);
    if current_box.intersects_solid_lookup_with(lookup, min_world_y, provider) {
        if !dest_box.intersects_solid_lookup_with(lookup, min_world_y, provider) {
            return MoveValidation::Accepted;
        }
        if dist_sq <= 0.65 * 0.65 {
            return MoveValidation::Accepted;
        }
        return MoveValidation::CollidedWithBlock;
    }

    if dest_box.intersects_solid_lookup_with(lookup, min_world_y, provider) {
        return MoveValidation::CollidedWithBlock;
    }

    let dist = dist_sq.sqrt();
    let steps = (dist / 0.25).ceil().clamp(1.0, 64.0) as usize;
    if sweep_clear(
        lookup,
        min_world_y,
        from,
        to,
        steps,
        player_height,
        provider,
    ) {
        return MoveValidation::Accepted;
    }

    if dy > 0.0
        && sweep_clear(
            lookup,
            min_world_y,
            from,
            (from.0, to.1, from.2),
            steps,
            player_height,
            provider,
        )
        && sweep_clear(
            lookup,
            min_world_y,
            (from.0, to.1, from.2),
            to,
            steps,
            player_height,
            provider,
        )
    {
        return MoveValidation::Accepted;
    }

    let xzy_clear = sweep_clear(
        lookup,
        min_world_y,
        from,
        (to.0, from.1, from.2),
        steps,
        player_height,
        provider,
    ) && sweep_clear(
        lookup,
        min_world_y,
        (to.0, from.1, from.2),
        (to.0, from.1, to.2),
        steps,
        player_height,
        provider,
    ) && sweep_clear(
        lookup,
        min_world_y,
        (to.0, from.1, to.2),
        to,
        steps,
        player_height,
        provider,
    );
    if xzy_clear {
        return MoveValidation::Accepted;
    }

    let zxy_clear = sweep_clear(
        lookup,
        min_world_y,
        from,
        (from.0, from.1, to.2),
        steps,
        player_height,
        provider,
    ) && sweep_clear(
        lookup,
        min_world_y,
        (from.0, from.1, to.2),
        (to.0, from.1, to.2),
        steps,
        player_height,
        provider,
    ) && sweep_clear(
        lookup,
        min_world_y,
        (to.0, from.1, to.2),
        to,
        steps,
        player_height,
        provider,
    );
    if zxy_clear {
        return MoveValidation::Accepted;
    }

    MoveValidation::CollidedWithBlock
}

/// Computes vanilla-style fall damage for a completed fall distance in blocks.
#[must_use]
pub fn compute_fall_damage(fall_distance: f64) -> f32 {
    if fall_distance <= 3.0 || !fall_distance.is_finite() {
        return 0.0;
    }
    ((fall_distance - 3.0).floor() as f32).clamp(0.0, 100.0)
}

#[cfg(test)]
mod tests {
    use rad_core::registry_provider::SyntheticFixtureRegistryProvider;

    use super::*;

    /// Air-only lookup: every position is collision-clear.
    struct AirLookup;

    impl BlockCollisionLookup for AirLookup {
        fn get_block_state(&mut self, _x: i32, _y: i32, _z: i32) -> u16 {
            0
        }
    }

    fn budgeted_move(
        budget: &mut MovementBudget,
        from: (f64, f64, f64),
        to: (f64, f64, f64),
        elapsed_secs: f64,
        allow_flight: bool,
        noclip: bool,
    ) -> MoveValidation {
        let provider = SyntheticFixtureRegistryProvider::minimal_valid();
        let mut lookup = AirLookup;
        validate_player_move_with_pose_lookup_with_budget(
            &mut lookup,
            -64,
            from,
            to,
            elapsed_secs,
            allow_flight,
            noclip,
            1.8,
            &provider,
            budget,
        )
    }

    fn stateless_move(
        from: (f64, f64, f64),
        to: (f64, f64, f64),
        elapsed_secs: f64,
        allow_flight: bool,
    ) -> MoveValidation {
        let provider = SyntheticFixtureRegistryProvider::minimal_valid();
        let mut lookup = AirLookup;
        validate_player_move_with_pose_lookup_with(
            &mut lookup,
            -64,
            from,
            to,
            elapsed_secs,
            allow_flight,
            false,
            1.8,
            &provider,
        )
    }

    #[test]
    fn packet_spam_cannot_exceed_speed_cap_plus_initial_slack_in_one_second() {
        // 100 attempts, 10ms apart, each 1 block (the old per-packet floor
        // granted ~110 blocks/sec here). Credit accrues only with real
        // elapsed time, so total accepted distance in the simulated second
        // is bounded by the initial burst (12 * 0.5 + 0.5) plus one second
        // of refill at the survival cap (12), i.e. at most 18 whole steps.
        let mut budget = MovementBudget::new();
        let mut pos = (0.5, 64.0, 0.5);
        let mut accepted_steps = 0;
        for _ in 0..100 {
            let to = (pos.0 + 1.0, pos.1, pos.2);
            if budgeted_move(&mut budget, pos, to, 0.01, false, false) == MoveValidation::Accepted {
                pos = to;
                accepted_steps += 1;
            }
        }
        assert!(
            accepted_steps <= 18,
            "spam accepted {accepted_steps} blocks in 1s, expected <= cap*1s + initial slack"
        );
        // And the bucket was genuinely usable, not just rejecting everything.
        assert!(accepted_steps >= 10, "accepted {accepted_steps} steps");
    }

    #[test]
    fn legitimate_20hz_sprint_and_creative_flight_pass() {
        // Vanilla sprint: ~5.6 blocks/sec at 20Hz = 0.28 blocks/packet.
        let mut budget = MovementBudget::new();
        let mut pos = (0.5, 64.0, 0.5);
        for _ in 0..200 {
            let to = (pos.0 + 0.28, pos.1, pos.2);
            assert_eq!(
                budgeted_move(&mut budget, pos, to, 0.05, false, false),
                MoveValidation::Accepted
            );
            pos = to;
        }

        // Creative flight: ~11 blocks/sec at 20Hz = 0.55 blocks/packet.
        let mut budget = MovementBudget::new();
        let mut pos = (0.5, 64.0, 0.5);
        for _ in 0..100 {
            let to = (pos.0 + 0.55, pos.1, pos.2);
            assert_eq!(
                budgeted_move(&mut budget, pos, to, 0.05, true, false),
                MoveValidation::Accepted
            );
            pos = to;
        }
    }

    #[test]
    fn bunched_packets_within_burst_after_stall_pass() {
        // Ten packets delivered back-to-back (elapsed ~0) after the first:
        // the burst allowance absorbs a sub-second network stall.
        let mut budget = MovementBudget::new();
        let mut pos = (0.5, 64.0, 0.5);
        let first = (pos.0 + 0.28, pos.1, pos.2);
        assert_eq!(
            budgeted_move(&mut budget, pos, first, 0.05, false, false),
            MoveValidation::Accepted
        );
        pos = first;
        for _ in 0..10 {
            let to = (pos.0 + 0.28, pos.1, pos.2);
            assert_eq!(
                budgeted_move(&mut budget, pos, to, 0.0, false, false),
                MoveValidation::Accepted
            );
            pos = to;
        }
    }

    #[test]
    fn rejected_move_does_not_consume_credit() {
        let mut budget = MovementBudget::new();
        let from = (0.5, 64.0, 0.5);
        // Prime with one accepted step, then attempt an impossible jump.
        let step = (from.0 + 0.28, from.1, from.2);
        assert_eq!(
            budgeted_move(&mut budget, from, step, 0.05, false, false),
            MoveValidation::Accepted
        );
        let credit_before = budget.credit_blocks();
        let far = (step.0 + 10.0, step.1, step.2);
        assert_eq!(
            budgeted_move(&mut budget, step, far, 0.0, false, false),
            MoveValidation::TooFast
        );
        assert_eq!(budget.credit_blocks(), credit_before);
        // A normal step still validates immediately afterwards.
        let next = (step.0 + 0.28, step.1, step.2);
        assert_eq!(
            budgeted_move(&mut budget, step, next, 0.0, false, false),
            MoveValidation::Accepted
        );
    }

    #[test]
    fn survival_sustained_upward_flight_is_rejected_but_creative_is_allowed() {
        // Rising 0.4 blocks per 50ms packet = 8 blocks/sec straight up,
        // every packet (no arc, no landing). Jump's first tick rises a
        // similar rate exactly once; sustaining it is flight.
        let mut budget = MovementBudget::new();
        let mut pos = (0.5, 64.0, 0.5);
        let mut accepted_up = 0.0;
        let mut first_rejection_at = None;
        for i in 0..40 {
            let to = (pos.0, pos.1 + 0.4, pos.2);
            match budgeted_move(&mut budget, pos, to, 0.05, false, false) {
                MoveValidation::Accepted => {
                    pos = to;
                    accepted_up += 0.4;
                }
                MoveValidation::TooFast => {
                    first_rejection_at = Some(i);
                    break;
                }
                other => panic!("unexpected validation {other:?}"),
            }
        }
        let rejected_at = first_rejection_at.expect("sustained ascent must be rejected");
        assert!(rejected_at < 40, "ascent was never rejected");
        // Accepted upward travel is bounded by the vertical burst (3)
        // plus refill (4 blocks/sec) over the simulated attempt window.
        let simulated_secs = f64::from(rejected_at + 1) * 0.05;
        assert!(
            accepted_up
                <= SURVIVAL_UP_BURST_BLOCKS + SURVIVAL_UP_REFILL_PER_SEC * simulated_secs + 1e-9,
            "accepted_up={accepted_up} at rejection after {simulated_secs}s"
        );

        // The identical ascent is legal in creative (flight-capable) mode.
        let mut budget = MovementBudget::new();
        let mut pos = (0.5, 64.0, 0.5);
        for _ in 0..40 {
            let to = (pos.0, pos.1 + 0.4, pos.2);
            assert_eq!(
                budgeted_move(&mut budget, pos, to, 0.05, true, false),
                MoveValidation::Accepted
            );
            pos = to;
        }
    }

    #[test]
    fn jump_rise_within_vertical_burst_passes() {
        // A single jump profile at 20Hz: rises ~0.42, 0.34, 0.25, ... blocks
        // per tick for ~7 ticks (peak ~8.4 blocks/sec, total ~1.25 blocks),
        // then falls. All rising packets stay inside the vertical burst.
        let mut budget = MovementBudget::new();
        let mut pos = (0.5, 64.0, 0.5);
        let mut vy = 0.42;
        for _ in 0..14 {
            let to = (pos.0, pos.1 + vy, pos.2);
            assert_eq!(
                budgeted_move(&mut budget, pos, to, 0.05, false, false),
                MoveValidation::Accepted,
                "jump step vy={vy}"
            );
            pos = to;
            vy -= 0.08; // vanilla gravity per tick
        }
    }

    #[test]
    fn stateless_validator_has_no_per_packet_time_floor() {
        let from = (0.5, 64.0, 0.5);
        // 1 block in 10ms: the old clamp(0.05, ..) floor accepted this.
        assert_eq!(
            stateless_move(from, (from.0 + 1.0, from.1, from.2), 0.01, false),
            MoveValidation::TooFast
        );
        // Normal 20Hz sprint step and jump rise still validate statelessly.
        assert_eq!(
            stateless_move(from, (from.0 + 0.28, from.1, from.2), 0.05, false),
            MoveValidation::Accepted
        );
        assert_eq!(
            stateless_move(from, (from.0, from.1 + 0.42, from.2), 0.05, false),
            MoveValidation::Accepted
        );
    }
}
