//! Hot-upgrade binary backup and automatic rollback guard.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Returns `<binary>.prev` for the given executable path.
pub fn backup_path_for(binary: &Path) -> PathBuf {
    let mut os = binary.as_os_str().to_os_string();
    os.push(".prev");
    PathBuf::from(os)
}

/// Copies `current_exe` to `<current_exe>.prev` before promoting a new binary,
/// ensuring all file handles are closed before returning.
pub fn backup_current_binary(current_exe: &Path) -> Result<PathBuf, String> {
    let prev = backup_path_for(current_exe);
    let bytes = std::fs::read(current_exe)
        .map_err(|e| format!("failed to read {} for backup: {e}", current_exe.display()))?;
    let mut file = std::fs::File::create(&prev)
        .map_err(|e| format!("failed to create backup {}: {e}", prev.display()))?;
    std::io::Write::write_all(&mut file, &bytes)
        .map_err(|e| format!("failed to write backup {}: {e}", prev.display()))?;
    let _ = file.sync_all();
    drop(file);
    Ok(prev)
}

/// Replaces the current process with `exe` and `args`, retrying `ETXTBSY` (`os error 26`)
/// up to 3 times with a 20ms backoff on Unix.
pub fn exec_with_etxtbsy_retry(exe: &Path, args: &[OsString]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        for attempt in 0..3 {
            let err = std::process::Command::new(exe).args(args).exec();
            if err.raw_os_error() == Some(26) && attempt < 2 {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            return Err(format!("exec failed: {err}"));
        }
        Err("exec failed after ETXTBSY retries".to_owned())
    }

    #[cfg(windows)]
    {
        std::process::Command::new(exe)
            .args(args)
            .spawn()
            .map_err(|e| format!("spawn failed: {e}"))?;
        std::process::exit(0);
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (exe, args);
        Err("exec is not supported on this platform".to_owned())
    }
}

/// Replaces the current process with `prev_binary` and `args`.
pub fn rollback_to_prev(prev_binary: &Path, args: &[OsString]) -> Result<(), String> {
    if !prev_binary.exists() {
        #[cfg(feature = "updater")]
        tracing::warn!(
            prev = %prev_binary.display(),
            "rollback binary missing; keeping current running process"
        );
        #[cfg(not(feature = "updater"))]
        eprintln!(
            "rollback binary missing ({}); keeping current running process",
            prev_binary.display()
        );
        return Ok(());
    }
    #[cfg(feature = "updater")]
    tracing::warn!(
        prev = %prev_binary.display(),
        "hot-upgrade health check failed; rolling back to previous binary"
    );
    #[cfg(not(feature = "updater"))]
    eprintln!(
        "hot-upgrade health check failed; rolling back to previous binary: {}",
        prev_binary.display()
    );

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(prev_binary).args(args).exec();
        Err(format!("rollback exec failed: {err}"))
    }

    #[cfg(windows)]
    {
        std::process::Command::new(prev_binary)
            .args(args)
            .spawn()
            .map_err(|e| format!("rollback spawn failed: {e}"))?;
        std::process::exit(1);
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = args;
        Err("rollback is not supported on this platform".to_owned())
    }
}

/// Watchdog guard that rolls back to `<binary>.prev` if not marked healthy in time.
#[derive(Clone)]
pub struct RollbackGuard {
    armed: Arc<AtomicBool>,
    prev_binary: PathBuf,
    passthrough_args: Vec<OsString>,
}

impl RollbackGuard {
    /// Creates an armed `RollbackGuard` targeting `prev_binary`.
    pub fn new(prev_binary: PathBuf, passthrough_args: Vec<OsString>) -> Self {
        Self {
            armed: Arc::new(AtomicBool::new(true)),
            prev_binary,
            passthrough_args,
        }
    }

    /// Marks the upgraded process as healthy, disarming any pending rollback.
    pub fn mark_healthy(&self) {
        self.armed.store(false, Ordering::SeqCst);
    }

    /// Returns `true` if the guard is still armed (not yet marked healthy).
    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    /// Immediately triggers a rollback if the guard is still armed.
    pub fn trigger_rollback_now(&self) -> Result<(), String> {
        if !self.is_armed() {
            return Ok(());
        }
        rollback_to_prev(&self.prev_binary, &self.passthrough_args)
    }

    /// Spawns a background watchdog thread that rolls back if still armed after `timeout`.
    pub fn spawn_watchdog(self, timeout: Duration) {
        let _ = std::thread::Builder::new()
            .name("radcore-rollback-watchdog".to_owned())
            .spawn(move || {
                std::thread::sleep(timeout);
                if self.is_armed() {
                    #[cfg(feature = "updater")]
                    tracing::error!(
                        timeout_secs = timeout.as_secs(),
                        prev = %self.prev_binary.display(),
                        "hot-upgrade startup timed out before becoming healthy; triggering rollback"
                    );
                    if let Err(err) = self.trigger_rollback_now() {
                        #[cfg(feature = "updater")]
                        tracing::error!(error = %err, "hot-upgrade rollback failed");
                        #[cfg(not(feature = "updater"))]
                        eprintln!("hot-upgrade rollback failed: {err}");
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_path_for_appends_prev_suffix() {
        let p = Path::new("/opt/radbyte/radproxy");
        assert_eq!(
            backup_path_for(p),
            PathBuf::from("/opt/radbyte/radproxy.prev")
        );

        let win = Path::new(r"C:\radbyte\radproxy.exe");
        assert_eq!(
            backup_path_for(win),
            PathBuf::from(r"C:\radbyte\radproxy.exe.prev")
        );
    }

    #[test]
    fn backup_current_binary_copies_file_to_prev() {
        let dir = std::env::temp_dir().join(format!("radcore-hot-upgrade-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let bin = dir.join("radproxy.bin");
        std::fs::write(&bin, b"binary-v1").expect("write test binary");

        let prev = backup_current_binary(&bin).expect("backup should succeed");
        assert_eq!(prev, backup_path_for(&bin));
        assert_eq!(std::fs::read(&prev).expect("read prev"), b"binary-v1");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rollback_guard_arms_and_disarms_on_healthy() {
        let guard = RollbackGuard::new(PathBuf::from("nonexistent.prev"), Vec::new());
        assert!(guard.is_armed());
        guard.mark_healthy();
        assert!(!guard.is_armed());
        assert!(guard.trigger_rollback_now().is_ok());
    }
}
