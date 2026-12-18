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

/// Scales incoming mob damage by difficulty (`easy` half+1, `hard` 1.5x).
#[must_use]
pub fn scale_damage_by_difficulty(damage: f32, difficulty: u8) -> f32 {
    match difficulty {
        1 => (damage / 2.0 + 1.0).min(damage),
        3 => damage * 1.5,
        _ => damage,
    }
}

/// Attacker side of one melee hit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AttackInput {
    /// Item/material base damage.
    pub base_damage: f32,
    /// Cooldown multiplier (`0.2..=1.0`, see [`attack_cooldown_multiplier`]).
    pub attack_strength: f32,
    /// Falling distance (blocks) since the attacker left the ground.
    pub fall_distance: f32,
    /// Attacker on ground.
    pub on_ground: bool,
    /// Attacker in water.
    pub in_water: bool,
    /// Attacker sprinting.
    pub sprinting: bool,
    /// Attack cooldown progress (`0..=1`).
    pub cooldown_progress: f32,
    /// Sharpness level.
    pub sharpness: u8,
    /// Smite/Bane of Arthropods level.
    pub smite: u8,
    /// Knockback enchantment level.
    pub knockback: u8,
    /// Sweeping Edge level.
    pub sweeping_edge: u8,
    /// Horizontal hit direction (unit-ish, attacker to target).
    pub direction: [f32; 2],
}

/// Defender side of one melee hit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DefenceInput {
    /// Armour points (`0..=20+`).
    pub armor: f32,
    /// Armour toughness.
    pub toughness: f32,
    /// Total Protection EPF (capped at 20 by the pipeline).
    pub protection_epf: u8,
    /// Resistance effect level (`0` = none).
    pub resistance: u8,
    /// Current absorption hearts.
    pub absorption_hp: f32,
    /// Shield active.
    pub blocking_shield: bool,
    /// Attacker is in the shield's front arc.
    pub attacker_in_front: bool,
    /// Attacker's weapon is an axe.
    pub attacker_axe: bool,
    /// Totem of undying held.
    pub has_totem: bool,
    /// Remaining hurt-immunity ticks.
    pub invulnerability_ticks: u32,
    /// Damage of the last hit that started the immunity window.
    pub last_damage: f32,
    /// Difficulty (`0` peaceful .. `3` hard). Pass `0` for player attacks:
    /// only mob damage against players is difficulty-scaled in vanilla.
    pub difficulty: u8,
}

/// Result of resolving one melee hit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DamageOutcome {
    /// Damage applied to health after absorption.
    pub damage_to_health: f32,
    /// Damage absorbed by absorption hearts.
    pub damage_to_absorption: f32,
    /// Absorption hearts left after the hit.
    pub absorption_left: f32,
    /// Knockback impulse `[x, y, z]`.
    pub knockback: [f32; 3],
    /// Shield disable ticks (`100` when axe-disabled).
    pub shield_disabled_ticks: u32,
    /// Totem of undying consumed.
    pub totem_saved: bool,
    /// Armour durability lost by the hit.
    pub armor_durability_loss: u32,
    /// Sweeping-edge area damage dealt to nearby mobs.
    pub sweep_damage: f32,
    /// Target health after the hit (`0` when lethal).
    pub remaining_health: f32,
    /// Target died (health reached `0` without a totem).
    pub died: bool,
}

/// One damage pipeline shared by players and mobs: cooldown-scaled attack
/// strength, critical-only-when-falling, sweeping, knockback, invulnerability,
/// shield arc/axe disable, armour+toughness, protection EPF, resistance and
/// absorption, totem of undying, armour durability and difficulty scaling.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn resolve_melee_hit(
    attack: &AttackInput,
    defence: &DefenceInput,
    target_health: f32,
) -> DamageOutcome {
    let critical = is_critical_hit(
        attack.fall_distance,
        attack.on_ground,
        attack.in_water,
        attack.sprinting,
        attack.cooldown_progress,
    );
    let mut raw = attack.base_damage.max(0.0) * attack.attack_strength.clamp(0.0, 1.0)
        + sharpness_bonus(attack.sharpness)
        + smite_or_bane_bonus(attack.smite);
    if critical {
        raw *= 1.5;
    }
    let sweep_damage = if !critical
        && !attack.sprinting
        && attack.cooldown_progress > 0.9
        && attack.sweeping_edge > 0
    {
        sweeping_edge_damage(attack.base_damage, attack.sweeping_edge)
    } else {
        0.0
    };

    let mut shield_disabled_ticks = 0;
    if defence.blocking_shield && defence.attacker_in_front {
        if defence.attacker_axe {
            shield_disabled_ticks = 100;
        } else {
            raw = 0.0;
        }
    }

    if defence.invulnerability_ticks > 0 {
        raw = if raw > defence.last_damage {
            (raw - defence.last_damage) * 0.5
        } else {
            0.0
        };
    }

    raw = apply_armor_and_toughness(raw, defence.armor.max(0.0), defence.toughness.max(0.0));
    raw = apply_protection_epf(raw, defence.protection_epf);
    let resistance = (1.0 - 0.2 * f32::from(defence.resistance)).max(0.0);
    raw *= resistance;
    raw = scale_damage_by_difficulty(raw, defence.difficulty);
    raw = raw.max(0.0);

    let armor_durability_loss = if raw > 0.0 {
        (raw / 4.0).floor().max(1.0) as u32
    } else {
        0
    };

    let to_absorption = raw.min(defence.absorption_hp.max(0.0));
    let mut to_health = raw - to_absorption;
    let remaining_absorption = defence.absorption_hp.max(0.0) - to_absorption;

    let mut totem_saved = false;
    if target_health - to_health <= 0.0 && defence.has_totem {
        totem_saved = true;
        to_health = (target_health - 1.0).max(0.0);
    }

    let remaining_health = (target_health - to_health).max(0.0);
    let died = remaining_health <= 0.0 && !totem_saved;

    let dir_len = (attack.direction[0] * attack.direction[0]
        + attack.direction[1] * attack.direction[1])
        .sqrt()
        .max(0.001);
    let kb_strength =
        0.4 + if attack.sprinting { 0.4 } else { 0.0 } + 0.5 * f32::from(attack.knockback);
    let knockback = [
        attack.direction[0] / dir_len * kb_strength,
        0.4_f32.min(kb_strength * 0.5),
        attack.direction[1] / dir_len * kb_strength,
    ];

    DamageOutcome {
        damage_to_health: to_health,
        damage_to_absorption: to_absorption,
        absorption_left: remaining_absorption,
        knockback,
        shield_disabled_ticks,
        totem_saved,
        armor_durability_loss,
        sweep_damage,
        remaining_health,
        died,
    }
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

    fn attack() -> AttackInput {
        AttackInput {
            base_damage: 5.0,
            attack_strength: 0.6,
            fall_distance: 0.0,
            on_ground: true,
            in_water: false,
            sprinting: false,
            cooldown_progress: 1.0,
            sharpness: 0,
            smite: 0,
            knockback: 0,
            sweeping_edge: 0,
            direction: [1.0, 0.0],
        }
    }

    fn defence() -> DefenceInput {
        DefenceInput {
            armor: 0.0,
            toughness: 0.0,
            protection_epf: 0,
            resistance: 0,
            absorption_hp: 0.0,
            blocking_shield: false,
            attacker_in_front: true,
            attacker_axe: false,
            has_totem: false,
            invulnerability_ticks: 0,
            last_damage: 0.0,
            difficulty: 0,
        }
    }

    #[test]
    fn melee_pipeline_is_exact_over_repeated_hits() {
        // raw = 5 * 0.6 = 3.0, no reductions.
        let mut hp = 20.0_f32;
        let mut durability = 0;
        for _ in 0..5 {
            let out = resolve_melee_hit(&attack(), &defence(), hp);
            hp = out.remaining_health;
            durability += out.armor_durability_loss;
            assert!((out.damage_to_health - 3.0).abs() < 1e-6);
            assert!((out.knockback[0] - 0.4).abs() < 1e-6);
            assert!((out.knockback[1] - 0.2).abs() < 1e-6);
        }
        assert!((hp - 5.0).abs() < 1e-6);
        assert_eq!(durability, 5);
        let lethal = resolve_melee_hit(&attack(), &defence(), 2.0);
        assert!(lethal.died);
        assert_eq!(lethal.remaining_health, 0.0);
    }

    #[test]
    fn melee_pipeline_armor_protection_resistance_and_difficulty() {
        let mut d = defence();
        d.armor = 20.0;
        d.toughness = 8.0;
        d.protection_epf = 20;
        let a = AttackInput {
            base_damage: 10.0,
            attack_strength: 1.0,
            ..attack()
        };
        let out = resolve_melee_hit(&a, &d, 20.0);
        // 10 -> armor/toughness 3.0 -> EPF 20 (x0.2) -> 0.6
        assert!((out.damage_to_health - 0.6).abs() < 1e-5);
        d.resistance = 1;
        let out = resolve_melee_hit(&a, &d, 20.0);
        assert!((out.damage_to_health - 0.48).abs() < 1e-5);
        d.resistance = 0;
        d.difficulty = 3;
        let out = resolve_melee_hit(&a, &d, 20.0);
        assert!((out.damage_to_health - 0.9).abs() < 1e-5);
        assert!((scale_damage_by_difficulty(10.0, 1) - 6.0).abs() < 1e-6);
        assert!((scale_damage_by_difficulty(10.0, 3) - 15.0).abs() < 1e-6);
    }

    #[test]
    fn invulnerability_halves_only_the_excess() {
        let mut d = defence();
        d.invulnerability_ticks = 10;
        d.last_damage = 4.0;
        // raw 3.0 <= last 4.0 -> nothing lands.
        let out = resolve_melee_hit(&attack(), &d, 20.0);
        assert_eq!(out.damage_to_health, 0.0);
        // raw 6.0 > last 4.0 -> (6 - 4) * 0.5 = 1.0
        let a = AttackInput {
            base_damage: 10.0,
            attack_strength: 0.6,
            ..attack()
        };
        let out = resolve_melee_hit(&a, &d, 20.0);
        assert!((out.damage_to_health - 1.0).abs() < 1e-6);
    }

    #[test]
    fn shield_arc_blocks_and_axe_disables_for_100_ticks() {
        let mut d = defence();
        d.blocking_shield = true;
        let out = resolve_melee_hit(&attack(), &d, 20.0);
        assert_eq!(out.damage_to_health, 0.0);
        d.attacker_axe = true;
        let out = resolve_melee_hit(&attack(), &d, 20.0);
        assert_eq!(out.shield_disabled_ticks, 100);
        assert!((out.damage_to_health - 3.0).abs() < 1e-6);
        // Behind the shield the hit lands normally.
        d.attacker_axe = false;
        d.attacker_in_front = false;
        let out = resolve_melee_hit(&attack(), &d, 20.0);
        assert!((out.damage_to_health - 3.0).abs() < 1e-6);
    }

    #[test]
    fn absorption_totem_and_sweeping_edge() {
        let mut d = defence();
        d.absorption_hp = 2.0;
        let out = resolve_melee_hit(&attack(), &d, 20.0);
        assert!((out.damage_to_absorption - 2.0).abs() < 1e-6);
        assert!((out.damage_to_health - 1.0).abs() < 1e-6);
        assert_eq!(out.absorption_left, 0.0);

        d.has_totem = true;
        d.absorption_hp = 0.0;
        let out = resolve_melee_hit(&attack(), &d, 2.0);
        assert!(out.totem_saved);
        assert!(!out.died);
        assert!((out.remaining_health - 1.0).abs() < 1e-6);

        let a = AttackInput {
            sweeping_edge: 3,
            ..attack()
        };
        let out = resolve_melee_hit(&a, &defence(), 20.0);
        assert!(out.sweep_damage > 0.0);
        // Sprinting or a non-charged attack disables sweeping.
        let out = resolve_melee_hit(
            &AttackInput {
                sprinting: true,
                ..a
            },
            &defence(),
            20.0,
        );
        assert_eq!(out.sweep_damage, 0.0);
        let out = resolve_melee_hit(
            &AttackInput {
                cooldown_progress: 0.5,
                ..a
            },
            &defence(),
            20.0,
        );
        assert_eq!(out.sweep_damage, 0.0);
    }
}
