//! Vanilla vehicles: boats (2-passenger, water/ice), minecarts (powered/detector/activator rails), and horse jump.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoatSurface {
    Water,
    Ice,
    Land,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct BoatState {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub vx: f64,
    pub vz: f64,
    pub yaw: f32,
    pub passengers: Vec<i32>,
    pub has_chest: bool,
}

impl BoatState {
    pub fn mount(&mut self, entity_id: i32) -> bool {
        if self.passengers.len() >= 2 || self.passengers.contains(&entity_id) {
            return false;
        }
        self.passengers.push(entity_id);
        true
    }

    pub fn dismount(&mut self, entity_id: i32) -> bool {
        let before = self.passengers.len();
        self.passengers.retain(|&id| id != entity_id);
        self.passengers.len() < before
    }

    pub fn step_paddle(&mut self, forward: f64, turn_deg: f32, surface: BoatSurface) {
        self.yaw = (self.yaw + turn_deg) % 360.0;
        let rad = f64::from(self.yaw).to_radians();
        let accel = match surface {
            BoatSurface::Water => 0.04,
            BoatSurface::Ice => 0.06,
            BoatSurface::Land => 0.015,
        };
        let friction = match surface {
            BoatSurface::Water => 0.90,
            BoatSurface::Ice => 0.985,
            BoatSurface::Land => 0.60,
        };
        self.vx = (self.vx - rad.sin() * forward * accel) * friction;
        self.vz = (self.vz + rad.cos() * forward * accel) * friction;
        self.x += self.vx;
        self.z += self.vz;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailKind {
    Normal,
    Powered { active: bool },
    Detector,
    Activator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinecartKind {
    Regular,
    Chest,
    Hopper,
    Furnace,
    Tnt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailTrigger {
    None,
    EmitDetectorSignal,
    IgniteTntOrEject,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinecartState {
    pub kind: MinecartKind,
    pub speed: f64,
}

impl MinecartState {
    pub fn step_on_rail(&mut self, rail: RailKind) -> RailTrigger {
        match rail {
            RailKind::Normal => {
                self.speed *= 0.96;
                RailTrigger::None
            }
            RailKind::Powered { active: true } => {
                self.speed = (self.speed + 0.06).min(0.4);
                RailTrigger::None
            }
            RailKind::Powered { active: false } => {
                self.speed *= 0.5;
                RailTrigger::None
            }
            RailKind::Detector => {
                self.speed *= 0.96;
                RailTrigger::EmitDetectorSignal
            }
            RailKind::Activator => {
                self.speed *= 0.96;
                RailTrigger::IgniteTntOrEject
            }
        }
    }
}

#[must_use]
pub fn compute_horse_jump_velocity(jump_bar: u8, jump_strength: f64) -> f64 {
    let clamped = f64::from(jump_bar.min(100)) / 100.0;
    let power = if clamped >= 0.9 {
        1.0
    } else {
        0.4 + 0.4 * clamped / 0.9
    };
    jump_strength * power
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boat_two_passengers_and_water_ice_physics() {
        let mut boat = BoatState::default();
        assert!(boat.mount(1));
        assert!(boat.mount(2));
        assert!(!boat.mount(3));
        boat.step_paddle(1.0, 0.0, BoatSurface::Ice);
        let ice_z = boat.z;
        assert!(ice_z > 0.0);
        assert!(boat.dismount(1));
        assert_eq!(boat.passengers, vec![2]);
    }

    #[test]
    fn minecart_powered_detector_activator_rails_and_horse_jump() {
        let mut cart = MinecartState {
            kind: MinecartKind::Tnt,
            speed: 0.1,
        };
        assert_eq!(
            cart.step_on_rail(RailKind::Powered { active: true }),
            RailTrigger::None
        );
        assert!(cart.speed > 0.1);
        assert_eq!(
            cart.step_on_rail(RailKind::Detector),
            RailTrigger::EmitDetectorSignal
        );
        assert_eq!(
            cart.step_on_rail(RailKind::Activator),
            RailTrigger::IgniteTntOrEject
        );
        assert!((compute_horse_jump_velocity(100, 0.7) - 0.7).abs() < 1e-9);
    }
}
