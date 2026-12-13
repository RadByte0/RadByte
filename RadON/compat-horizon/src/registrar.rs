//! Registrar trait for hook registration.
//!
//! Horizon mods register their capabilities (blocks, items, entities,
//! commands, worldgen, ...) through a registrar provided during the
//! `register` hook. RadON exposes only the subset that can be served by the
//! current host; everything else returns an explanatory error.

/// A registrar provided to `Hooks::register` during server startup.
pub trait Registrar: Send + Sync {
    /// Register a block part provider for a block state id.
    fn register_block_part(
        &mut self,
        _block_id: i32,
        _part: Box<dyn crate::parts::BlockPart>,
    ) -> Result<(), String> {
        Err("register_block_part is not implemented by RadON guests".to_string())
    }

    /// Register an item part provider.
    fn register_item_part(
        &mut self,
        _item_id: i32,
        _part: Box<dyn crate::parts::ItemPart>,
    ) -> Result<(), String> {
        Err("register_item_part is not implemented by RadON guests".to_string())
    }

    /// Register an entity part provider.
    fn register_entity_part(
        &mut self,
        _entity_id: i32,
        _part: Box<dyn crate::parts::EntityPart>,
    ) -> Result<(), String> {
        Err("register_entity_part is not implemented by RadON guests".to_string())
    }

    /// Register a fluid part provider.
    fn register_fluid_part(
        &mut self,
        _fluid_id: i32,
        _part: Box<dyn crate::parts::FluidPart>,
    ) -> Result<(), String> {
        Err("register_fluid_part is not implemented by RadON guests".to_string())
    }

    /// Register a player part provider.
    fn register_player_part(
        &mut self,
        _player_id: i32,
        _part: Box<dyn crate::parts::PlayerPart>,
    ) -> Result<(), String> {
        Err("register_player_part is not implemented by RadON guests".to_string())
    }

    /// Register a container part provider.
    fn register_container_part(
        &mut self,
        _container_id: i32,
        _part: Box<dyn crate::parts::ContainerPart>,
    ) -> Result<(), String> {
        Err("register_container_part is not implemented by RadON guests".to_string())
    }

    /// Register a command handler for a command name.
    fn register_command(
        &mut self,
        _command: &str,
        _handler: Box<dyn Fn(&str) -> bool + Send + Sync>,
    ) -> Result<(), String> {
        Err("register_command is not implemented by RadON guests".to_string())
    }
}
