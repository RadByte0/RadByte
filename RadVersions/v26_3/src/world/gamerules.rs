#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameRuleValue {
    Bool(bool),
    Int(i32),
}

#[derive(Debug, Clone)]
pub struct GameRules {
    pub keep_inventory: bool,
    pub do_daylight_cycle: bool,
    pub do_weather_cycle: bool,
    pub mob_griefing: bool,
    pub do_mob_spawning: bool,
    pub do_fire_tick: bool,
    pub do_tile_drops: bool,
    pub do_mob_loot: bool,
    pub do_immediate_respawn: bool,
    pub fall_damage: bool,
    pub drowning_damage: bool,
    pub fire_damage: bool,
    pub freeze_damage: bool,
    pub natural_regeneration: bool,
    pub random_tick_speed: i32,
    pub spawn_radius: i32,
    pub players_sleeping_percentage: i32,
    pub max_entity_cramming: i32,
    pub command_block_output: bool,
}

impl Default for GameRules {
    fn default() -> Self {
        Self {
            keep_inventory: false,
            do_daylight_cycle: true,
            do_weather_cycle: true,
            mob_griefing: true,
            do_mob_spawning: true,
            do_fire_tick: true,
            do_tile_drops: true,
            do_mob_loot: true,
            do_immediate_respawn: false,
            fall_damage: true,
            drowning_damage: true,
            fire_damage: true,
            freeze_damage: true,
            natural_regeneration: true,
            random_tick_speed: 3,
            spawn_radius: 10,
            players_sleeping_percentage: 100,
            max_entity_cramming: 24,
            command_block_output: true,
        }
    }
}

impl GameRules {
    pub fn get(&self, name: &str) -> Option<GameRuleValue> {
        match name {
            "keepInventory" => Some(GameRuleValue::Bool(self.keep_inventory)),
            "doDaylightCycle" => Some(GameRuleValue::Bool(self.do_daylight_cycle)),
            "doWeatherCycle" => Some(GameRuleValue::Bool(self.do_weather_cycle)),
            "mobGriefing" => Some(GameRuleValue::Bool(self.mob_griefing)),
            "doMobSpawning" => Some(GameRuleValue::Bool(self.do_mob_spawning)),
            "doFireTick" => Some(GameRuleValue::Bool(self.do_fire_tick)),
            "doTileDrops" => Some(GameRuleValue::Bool(self.do_tile_drops)),
            "doMobLoot" => Some(GameRuleValue::Bool(self.do_mob_loot)),
            "doImmediateRespawn" => Some(GameRuleValue::Bool(self.do_immediate_respawn)),
            "fallDamage" => Some(GameRuleValue::Bool(self.fall_damage)),
            "drowningDamage" => Some(GameRuleValue::Bool(self.drowning_damage)),
            "fireDamage" => Some(GameRuleValue::Bool(self.fire_damage)),
            "freezeDamage" => Some(GameRuleValue::Bool(self.freeze_damage)),
            "naturalRegeneration" => Some(GameRuleValue::Bool(self.natural_regeneration)),
            "randomTickSpeed" => Some(GameRuleValue::Int(self.random_tick_speed)),
            "spawnRadius" => Some(GameRuleValue::Int(self.spawn_radius)),
            "playersSleepingPercentage" => {
                Some(GameRuleValue::Int(self.players_sleeping_percentage))
            }
            "maxEntityCramming" => Some(GameRuleValue::Int(self.max_entity_cramming)),
            "commandBlockOutput" => Some(GameRuleValue::Bool(self.command_block_output)),
            _ => None,
        }
    }

    pub fn set(&mut self, name: &str, value: &str) -> Result<GameRuleValue, String> {
        let parse_bool = || {
            value
                .parse::<bool>()
                .map_err(|_| format!("invalid boolean for {name}: {value}"))
        };
        let parse_int = || {
            value
                .parse::<i32>()
                .map_err(|_| format!("invalid integer for {name}: {value}"))
        };

        let updated = match name {
            "keepInventory" => {
                self.keep_inventory = parse_bool()?;
                GameRuleValue::Bool(self.keep_inventory)
            }
            "doDaylightCycle" => {
                self.do_daylight_cycle = parse_bool()?;
                GameRuleValue::Bool(self.do_daylight_cycle)
            }
            "doWeatherCycle" => {
                self.do_weather_cycle = parse_bool()?;
                GameRuleValue::Bool(self.do_weather_cycle)
            }
            "mobGriefing" => {
                self.mob_griefing = parse_bool()?;
                GameRuleValue::Bool(self.mob_griefing)
            }
            "doMobSpawning" => {
                self.do_mob_spawning = parse_bool()?;
                GameRuleValue::Bool(self.do_mob_spawning)
            }
            "doFireTick" => {
                self.do_fire_tick = parse_bool()?;
                GameRuleValue::Bool(self.do_fire_tick)
            }
            "doTileDrops" => {
                self.do_tile_drops = parse_bool()?;
                GameRuleValue::Bool(self.do_tile_drops)
            }
            "doMobLoot" => {
                self.do_mob_loot = parse_bool()?;
                GameRuleValue::Bool(self.do_mob_loot)
            }
            "doImmediateRespawn" => {
                self.do_immediate_respawn = parse_bool()?;
                GameRuleValue::Bool(self.do_immediate_respawn)
            }
            "fallDamage" => {
                self.fall_damage = parse_bool()?;
                GameRuleValue::Bool(self.fall_damage)
            }
            "drowningDamage" => {
                self.drowning_damage = parse_bool()?;
                GameRuleValue::Bool(self.drowning_damage)
            }
            "fireDamage" => {
                self.fire_damage = parse_bool()?;
                GameRuleValue::Bool(self.fire_damage)
            }
            "freezeDamage" => {
                self.freeze_damage = parse_bool()?;
                GameRuleValue::Bool(self.freeze_damage)
            }
            "naturalRegeneration" => {
                self.natural_regeneration = parse_bool()?;
                GameRuleValue::Bool(self.natural_regeneration)
            }
            "randomTickSpeed" => {
                self.random_tick_speed = parse_int()?;
                GameRuleValue::Int(self.random_tick_speed)
            }
            "spawnRadius" => {
                self.spawn_radius = parse_int()?;
                GameRuleValue::Int(self.spawn_radius)
            }
            "playersSleepingPercentage" => {
                self.players_sleeping_percentage = parse_int()?;
                GameRuleValue::Int(self.players_sleeping_percentage)
            }
            "maxEntityCramming" => {
                self.max_entity_cramming = parse_int()?;
                GameRuleValue::Int(self.max_entity_cramming)
            }
            "commandBlockOutput" => {
                self.command_block_output = parse_bool()?;
                GameRuleValue::Bool(self.command_block_output)
            }
            _ => return Err(format!("unknown gamerule: {name}")),
        };
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamerules_defaults_get_and_set_work() {
        let mut rules = GameRules::default();
        assert_eq!(rules.get("keepInventory"), Some(GameRuleValue::Bool(false)));
        assert_eq!(rules.get("randomTickSpeed"), Some(GameRuleValue::Int(3)));
        assert_eq!(
            rules.set("keepInventory", "true"),
            Ok(GameRuleValue::Bool(true))
        );
        assert_eq!(
            rules.set("randomTickSpeed", "10"),
            Ok(GameRuleValue::Int(10))
        );
        assert!(rules.set("unknownRule", "true").is_err());
    }
}
