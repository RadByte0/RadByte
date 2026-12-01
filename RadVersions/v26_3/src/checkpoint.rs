//! Combined checkpoint format for the synchronous 26.3 gameplay state.

use std::collections::{HashMap, HashSet};
use std::io;

use crate::net::DllPlayerState;
use crate::world::{WorldState, containers::ContainerStore};

const MAGIC: &[u8] = b"RB26GS01";
const MAX_BYTES: usize = 256 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid 26.3 gameplay checkpoint",
    )
}

/// Encodes chunk, chest, and player sections into a single host blob.
pub fn save(
    world: &WorldState,
    chests: &ContainerStore,
    players: &HashMap<u64, DllPlayerState>,
) -> io::Result<Vec<u8>> {
    let mut output = MAGIC.to_vec();
    let player_entries: Vec<_> = players.iter().collect();
    for section in [
        world.save_chunk_checkpoint()?,
        chests.save_checkpoint()?,
        serde_json::to_vec(&player_entries).map_err(io::Error::other)?,
    ] {
        let size = u32::try_from(section.len()).map_err(io::Error::other)?;
        if output.len().saturating_add(4).saturating_add(section.len()) > MAX_BYTES {
            return Err(io::Error::other(
                "26.3 gameplay checkpoint exceeds host blob capacity",
            ));
        }
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&section);
    }
    Ok(output)
}

/// Validates the complete checkpoint and reconstructs the player map without transport handles.
/// The supplied world must be initialized with the matching version registries.
pub fn restore(
    world: &mut WorldState,
    chests: &mut ContainerStore,
    players: &mut HashMap<u64, DllPlayerState>,
    bytes: &[u8],
) -> io::Result<()> {
    fn section<'a>(remaining: &mut &'a [u8]) -> io::Result<&'a [u8]> {
        let (size, rest) = remaining.split_at_checked(4).ok_or_else(invalid)?;
        let size = u32::from_le_bytes(size.try_into().map_err(|_| invalid())?) as usize;
        let (data, tail) = rest.split_at_checked(size).ok_or_else(invalid)?;
        *remaining = tail;
        Ok(data)
    }
    if bytes.len() > MAX_BYTES {
        return Err(invalid());
    }
    let mut remaining = bytes.strip_prefix(MAGIC).ok_or_else(invalid)?;
    let world_data = section(&mut remaining)?;
    let new_chests = ContainerStore::restore_checkpoint(section(&mut remaining)?)?;
    let player_entries: Vec<(u64, DllPlayerState)> =
        serde_json::from_slice(section(&mut remaining)?).map_err(|_| invalid())?;
    let mut entity_ids = HashSet::with_capacity(player_entries.len());
    let mut profiles = HashSet::with_capacity(player_entries.len());
    let mut new_players = HashMap::with_capacity(player_entries.len());
    for (session_id, player) in player_entries {
        player.validate_checkpoint()?;
        if !entity_ids.insert(player.checkpoint_entity_id())
            || !profiles.insert(player.checkpoint_uuid())
            || new_players.insert(session_id, player).is_some()
        {
            return Err(invalid());
        }
    }
    if !remaining.is_empty() {
        return Err(invalid());
    }
    world.restore_chunk_checkpoint(world_data)?;
    *chests = new_chests;
    *players = new_players;
    Ok(())
}
