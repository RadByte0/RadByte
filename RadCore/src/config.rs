//! Shared atomic configuration reload and backup helpers for `RadByte` launchers.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use arc_swap::{ArcSwap, Guard};

/// Thread-safe, lock-free-read configuration container with serialized atomic reloads.
pub struct AtomicConfig<T> {
    inner: ArcSwap<T>,
    reload_lock: Mutex<()>,
}

impl<T> AtomicConfig<T> {
    /// Creates a new [`AtomicConfig`] initialized with `initial`.
    #[must_use]
    pub fn new(initial: T) -> Self {
        Self {
            inner: ArcSwap::from_pointee(initial),
            reload_lock: Mutex::new(()),
        }
    }

    /// Loads a lock-free snapshot of the current configuration.
    #[must_use]
    pub fn load(&self) -> Guard<Arc<T>> {
        self.inner.load()
    }

    /// Serializes a reload attempt, validating via `loader` before swapping.
    /// If `loader` returns `Err`, the previous configuration remains active.
    pub fn reload_with<F, E>(&self, loader: F) -> Result<(), E>
    where
        F: FnOnce() -> Result<T, E>,
    {
        let _guard = self.reload_lock.lock().expect("reload_lock poisoned");
        let next = loader()?;
        self.inner.store(Arc::new(next));
        Ok(())
    }
}

/// Copies `path` to `<path>.bak` before performing an automated schema migration.
pub fn backup_config_file(path: &Path) -> std::io::Result<PathBuf> {
    let mut os = path.as_os_str().to_owned();
    os.push(".bak");
    let bak_path = PathBuf::from(os);
    std::fs::copy(path, &bak_path)?;
    Ok(bak_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_config_updates_on_ok_and_preserves_on_err() {
        let cfg = AtomicConfig::new(42u32);
        assert_eq!(**cfg.load(), 42);

        assert!(cfg.reload_with(|| Ok::<_, &str>(100)).is_ok());
        assert_eq!(**cfg.load(), 100);

        assert!(cfg.reload_with(|| Err::<u32, _>("syntax error")).is_err());
        assert_eq!(**cfg.load(), 100);
    }
}
