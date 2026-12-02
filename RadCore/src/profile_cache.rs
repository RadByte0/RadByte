//! Persistent cache for profiles that have already passed an authenticated login.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::packet::login::GameProfileProperty;

const CACHE_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedProfile {
    uuid: Uuid,
    username: String,
    properties: Vec<GameProfileProperty>,
    cached_at: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    profiles: Vec<CachedProfile>,
}

/// Disk-backed profiles keyed by the authenticated UUID.
///
/// Cache entries can restore signed skin properties after a verified forwarding request omits
/// them. They are deliberately never sufficient to authenticate a connection by themselves.
pub struct ProfileCache {
    path: PathBuf,
    profiles: Mutex<HashMap<Uuid, CachedProfile>>,
}

impl ProfileCache {
    /// Loads `<directory>/profile_cache.json`, tolerating a missing or malformed cache file.
    #[must_use]
    pub fn load_from_dir(directory: &Path) -> Self {
        let path = directory.join("profile_cache.json");
        let profiles = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CacheFile>(&bytes).ok())
            .filter(|cache| cache.schema == CACHE_SCHEMA)
            .map(|cache| {
                cache
                    .profiles
                    .into_iter()
                    .map(|profile| (profile.uuid, profile))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            path,
            profiles: Mutex::new(profiles),
        }
    }

    /// Stores authenticated properties, or restores signed textures for the same verified UUID.
    /// Empty property lists never overwrite a cached profile.
    pub fn resolve_verified(
        &self,
        uuid: Uuid,
        username: &str,
        properties: Vec<GameProfileProperty>,
    ) -> (Vec<GameProfileProperty>, io::Result<()>) {
        let Ok(mut profiles) = self.profiles.lock() else {
            return (
                properties,
                Err(io::Error::other("profile cache lock poisoned")),
            );
        };

        if !properties.is_empty() {
            profiles.insert(
                uuid,
                CachedProfile {
                    uuid,
                    username: username.to_owned(),
                    properties: properties.clone(),
                    cached_at: unix_timestamp(),
                },
            );
            let save_result = self.save_locked(&profiles);
            return (properties, save_result);
        }

        let recovered = profiles
            .get(&uuid)
            .filter(|profile| profile.username.eq_ignore_ascii_case(username))
            .map(|profile| {
                profile
                    .properties
                    .iter()
                    .filter(|property| {
                        property.name == "textures"
                            && property.signature.as_ref().is_some_and(|s| !s.is_empty())
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        (recovered, Ok(()))
    }

    fn save_locked(&self, profiles: &HashMap<Uuid, CachedProfile>) -> io::Result<()> {
        let mut entries: Vec<_> = profiles.values().cloned().collect();
        entries.sort_by_key(|profile| profile.uuid);
        let bytes = serde_json::to_vec_pretty(&CacheFile {
            schema: CACHE_SCHEMA,
            profiles: entries,
        })
        .map_err(io::Error::other)?;
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let tmp = self
            .path
            .with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, bytes)?;
        // `rename` replaces an existing destination atomically on Unix, but fails when the
        // destination exists on Windows. Move the old cache aside first, then restore it if
        // installing the new file fails so repeated logins keep refreshing the durable cache.
        let backup = self
            .path
            .with_extension(format!("json.{}.bak", std::process::id()));
        let had_previous = self.path.exists();
        if had_previous {
            if backup.exists() {
                std::fs::remove_file(&backup)?;
            }
            std::fs::rename(&self.path, &backup)?;
        }
        if let Err(error) = std::fs::rename(&tmp, &self.path) {
            let _ = std::fs::remove_file(&tmp);
            if had_previous {
                let _ = std::fs::rename(&backup, &self.path);
            }
            return Err(error);
        }
        if had_previous {
            std::fs::remove_file(backup)?;
        }
        Ok(())
    }
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_verified_uuid_can_recover_signed_textures_after_restart() {
        let dir = std::env::temp_dir().join(format!("rad-profile-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uuid = Uuid::from_u128(0x1234);
        let texture = GameProfileProperty {
            name: "textures".into(),
            value: "signed-value".into(),
            signature: Some("signed-signature".into()),
        };
        let cache = ProfileCache::load_from_dir(&dir);
        let (stored, result) = cache.resolve_verified(uuid, "Player", vec![texture.clone()]);
        assert_eq!(stored, vec![texture.clone()]);
        assert!(result.is_ok());

        let reloaded = ProfileCache::load_from_dir(&dir);
        let (recovered, result) = reloaded.resolve_verified(uuid, "player", Vec::new());
        assert!(result.is_ok());
        assert_eq!(recovered, vec![texture.clone()]);
        let (wrong_user, _) =
            reloaded.resolve_verified(Uuid::from_u128(0x5678), "Player", Vec::new());
        assert!(wrong_user.is_empty());
        let second = GameProfileProperty {
            name: "textures".into(),
            value: "second-value".into(),
            signature: Some("second-signature".into()),
        };
        let (_, result) =
            reloaded.resolve_verified(Uuid::from_u128(0x5678), "OtherPlayer", vec![second.clone()]);
        assert!(result.is_ok());
        let reloaded_again = ProfileCache::load_from_dir(&dir);
        assert_eq!(
            reloaded_again
                .resolve_verified(uuid, "Player", Vec::new())
                .0,
            vec![texture]
        );
        assert_eq!(
            reloaded_again
                .resolve_verified(Uuid::from_u128(0x5678), "OtherPlayer", Vec::new())
                .0,
            vec![second]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
