//! Part traits mirroring Horizon's part system for entities, blocks, items,
//! containers and other world objects.
//!
//! RadON does not currently expose world-part mutation hooks to WASM guests,
//! so these traits are declared as markers: implementing them is a
//! compile-time declaration that a mod *would* use the corresponding Horizon
//! feature, but mutating methods return [`Err`] with an explanatory message
//! until the corresponding host hook exists. Read-only accessors are
//! implemented by the mod itself.

/// A block in the world.
pub trait BlockPart {
    /// Returns the block's `(x, y, z)` position.
    fn block_pos(&self) -> (i32, i32, i32);

    /// Returns the block's global state id.
    fn block_state(&self) -> i32;

    /// Replaces the block's state.
    ///
    /// # Errors
    /// Always fails today: RadON guests cannot mutate world parts.
    fn set_block_state(&mut self, _state: i32) -> Result<(), String> {
        Err("BlockPart::set_block_state is not implemented by RadON guests".to_string())
    }
}

/// An item held by a player or stored in a container.
pub trait ItemPart {
    /// Returns the item type id.
    fn item_id(&self) -> i32;

    /// Returns the stack size.
    fn item_count(&self) -> i32;

    /// Replaces the stack size.
    ///
    /// # Errors
    /// Always fails today: RadON guests cannot mutate world parts.
    fn set_item_count(&mut self, _count: i32) -> Result<(), String> {
        Err("ItemPart::set_item_count is not implemented by RadON guests".to_string())
    }
}

/// An entity in the world.
pub trait EntityPart {
    /// Returns the entity id.
    fn entity_id(&self) -> i32;

    /// Returns the entity x coordinate.
    fn entity_x(&self) -> f64;

    /// Returns the entity y coordinate.
    fn entity_y(&self) -> f64;

    /// Returns the entity z coordinate.
    fn entity_z(&self) -> f64;

    /// Teleports the entity to `(x, y, z)`.
    ///
    /// # Errors
    /// Always fails today: RadON guests cannot mutate world parts.
    fn set_entity_pos(&mut self, _x: f64, _y: f64, _z: f64) -> Result<(), String> {
        Err("EntityPart::set_entity_pos is not implemented by RadON guests".to_string())
    }
}

/// A container (chest, furnace, ...).
pub trait ContainerPart {
    /// Returns the container id.
    fn container_id(&self) -> i32;

    /// Returns the number of slots in the container.
    fn container_slot_count(&self) -> i32;

    /// Returns the item id in `slot`, or `None` when the slot is empty or
    /// out of range.
    fn container_slot_item(&self, _slot: i32) -> Option<i32> {
        None
    }
}

/// A fluid in the world.
pub trait FluidPart {
    /// Returns the fluid type id.
    fn fluid_id(&self) -> i32;

    /// Returns the fluid level.
    fn fluid_level(&self) -> i32;
}

/// A player (or player-like entity).
pub trait PlayerPart {
    /// Returns the player entity id.
    fn player_id(&self) -> i32;

    /// Returns the player's username.
    fn player_name(&self) -> &str;

    /// Returns the player's gamemode id.
    fn player_gamemode(&self) -> i32;

    /// Returns the player's experience level.
    fn player_level(&self) -> i32;

    /// Returns the player's experience points.
    fn player_xp(&self) -> i32;

    /// Returns the player's health.
    fn player_health(&self) -> f32;

    /// Returns the player's food level.
    fn player_food(&self) -> i32;

    /// Returns the player's remaining air.
    fn player_air(&self) -> i32;

    /// Returns whether the player is flying.
    fn player_fly(&self) -> bool;

    /// Returns the player's flying speed.
    fn player_fly_speed(&self) -> f32;

    /// Returns the player's walking speed.
    fn player_walk_speed(&self) -> f32;
}
