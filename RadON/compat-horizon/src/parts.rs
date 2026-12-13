//! Part traits mirroring Horizon's part system for entities, blocks, items,
//! containers and other world objects.
//!
//! RadON does not currently expose world-part mutation hooks to WASM guests,
//! so these traits are declared as markers: implementing them is a compile-time
//! declaration that a mod *would* use the corresponding Horizon feature, but
//! calling any method returns [`Err`] with an explanatory message until the
//! corresponding host hook is implemented.

/// A block in the world.
pub trait BlockPart {
    fn block_pos(&self) -> (i32, i32, i32);
    fn block_state(&self) -> i32;
    fn set_block_state(&mut self, _state: i32) -> Result<(), String> {
        Err("BlockPart::set_block_state is not implemented by RadON guests".to_string())
    }
}

/// An item held by a player or in a container.
pub trait ItemPart {
    fn item_id(&self) -> i32;
    fn item_count(&self) -> i32;
    fn set_item_count(&mut self, _count: i32) -> Result<(), String> {
        Err("ItemPart::set_item_count is not implemented by RadON guests".to_string())
    }
}

/// An entity in the world.
pub trait EntityPart {
    fn entity_id(&self) -> i32;
    fn entity_x(&self) -> f64;
    fn entity_y(&self) -> f64;
    fn entity_z(&self) -> f64;
    fn set_entity_pos(&mut self, _x: f64, _y: f64, _z: f64) -> Result<(), String> {
        Err("EntityPart::set_entity_pos is not implemented by RadON guests".to_string())
    }
}

/// A container (chest, furnace, etc.).
pub trait ContainerPart {
    fn container_id(&self) -> i32;
    fn container_slot_count(&self) -> i32;
    fn container_slot_item(&self, _slot: i32) -> Option<i32> {
        None
    }
}

/// A fluid in the world.
pub trait FluidPart {
    fn fluid_id(&self) -> i32;
    fn fluid_level(&self) -> i32;
}

/// A player (or player-like entity).
pub trait PlayerPart {
    fn player_id(&self) -> i32;
    fn player_name(&self) -> &str;
    fn player_gamemode(&self) -> i32;
    fn player_level(&self) -> i32;
    fn player_xp(&self) -> i32;
    fn player_health(&self) -> f32;
    fn player_food(&self) -> i32;
    fn player_air(&self) -> i32;
    fn player_fly(&self) -> bool;
    fn player_fly_speed(&self) -> f32;
    fn player_walk_speed(&self) -> f32;
}
