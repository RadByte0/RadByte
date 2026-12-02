//! Vanilla combat mechanics: attack cooldown, crits, sweeping edge, shields, armor/toughness, and enchantments.

#[must_use]
pub fn attack_cooldown_multiplier(ticks_since_last: u32, attack_speed: f32) -> f32 {
    let cooldown_ticks = (20.0 / attack_speed.max(0.1)).max(1.0);
    let progress = ((ticks_since_last as f32 + 0.5) / cooldown_ticks).clamp(0.0, 1.0);
    0.2 + progress * progress * 0.8
}

#[must_use]
pub fn is_critical_hit(
    fall_distance: f32,
    on_ground: bool,
    in_water: bool,
    sprinting: bool,
    cooldown_progress: f32,
) -> bool {
    fall_distance > 0.0 && !on_ground && !in_water && !sprinting && cooldown_progress > 0.9
}

#[must_use]
pub fn sweeping_edge_damage(base_damage: f32, level: u8) -> f32 {
    if level == 0 {
        1.0
    } else {
        1.0 + base_damage * (f32::from(level) / (f32::from(level) + 1.0))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShieldBlockOutcome {
    NotBlocked,
    Blocked,
    DisabledByAxe { disable_ticks: u32 },
}

#[must_use]
pub const fn resolve_shield_block(blocking: bool, attacker_using_axe: bool) -> ShieldBlockOutcome {
    if !blocking {
        return ShieldBlockOutcome::NotBlocked;
    }
    if attacker_using_axe {
        ShieldBlockOutcome::DisabledByAxe { disable_ticks: 100 }
    } else {
        ShieldBlockOutcome::Blocked
    }
}

/// Vanilla Java Edition armor + toughness damage reduction formula.
#[must_use]
pub fn apply_armor_and_toughness(damage: f32, armor: f32, toughness: f32) -> f32 {
    if damage <= 0.0 {
        return 0.0;
    }
    let effective = (armor - (4.0 * damage) / (toughness + 8.0)).max(armor * 0.2);
    let clamped = effective.clamp(0.0, 20.0);
    damage * (1.0 - clamped / 25.0)
}

/// Vanilla Protection EPF reduction (capped at 20 EPF = 80% reduction).
#[must_use]
pub fn apply_protection_epf(damage: f32, total_epf: u8) -> f32 {
    let epf = f32::from(total_epf.min(20));
    damage * (1.0 - epf / 25.0)
}

#[must_use]
pub fn sharpness_bonus(level: u8) -> f32 {
    if level == 0 {
        0.0
    } else {
        0.5 * f32::from(level) + 0.5
    }
}

#[must_use]
pub fn smite_or_bane_bonus(level: u8) -> f32 {
    2.5 * f32::from(level)
}

#[must_use]
pub fn unbreaking_consumes_durability(level: u8, roll: f32, is_armor: bool) -> bool {
    if level == 0 {
        return true;
    }
    if is_armor {
        roll < (0.6 + 0.4 / (f32::from(level) + 1.0))
    } else {
        roll < (1.0 / (f32::from(level) + 1.0))
    }
}

#[must_use]
pub const fn mending_repair_amount(xp_points: u32) -> u32 {
    xp_points.saturating_mul(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combat_cooldown_crits_sweeping_and_shield_axe_disable() {
        assert!((attack_cooldown_multiplier(20, 4.0) - 1.0).abs() < 1e-6);
        assert!(is_critical_hit(1.2, false, false, false, 1.0));
        assert!(!is_critical_hit(1.2, true, false, false, 1.0));
        assert!(sweeping_edge_damage(6.0, 3) > 5.0);
        assert_eq!(
            resolve_shield_block(true, false),
            ShieldBlockOutcome::Blocked
        );
        assert_eq!(
            resolve_shield_block(true, true),
            ShieldBlockOutcome::DisabledByAxe { disable_ticks: 100 }
        );
    }

    #[test]
    fn armor_toughness_protection_epf_and_enchantment_formulas() {
        let reduced = apply_armor_and_toughness(10.0, 20.0, 8.0);
        assert!(reduced > 0.0 && reduced < 5.0);
        assert!((apply_protection_epf(10.0, 20) - 2.0).abs() < 1e-6);
        assert!((sharpness_bonus(5) - 3.0).abs() < 1e-6);
        assert!((smite_or_bane_bonus(5) - 12.5).abs() < 1e-6);
        assert!(!unbreaking_consumes_durability(3, 0.9, false));
        assert_eq!(mending_repair_amount(5), 10);
    }
}
