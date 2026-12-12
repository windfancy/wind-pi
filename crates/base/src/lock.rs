//! Cross-process file leases for the write paths.
//!
//! `ToolContext::file_lock` serialises writes inside one process. Two wind-pi
//! processes still race: A reads a file, B rewrites it, A writes back its stale
//! copy. This is the second layer the multiprocess design calls a file lease: a
//! lock file next to the target names its owner, and a crashed owner is
//! detected instead of locking the file forever.
//!
//! The lock file is the only source of truth; platform lock semantics are not
//! used, because a leftover lock file plus no liveness check is exactly the
//! failure this avoids.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a write path waits for another owner before failing.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// A lock file whose owner cannot be parsed is taken over after this long.
const STALE_AFTER: Duration = Duration::from_secs(75);

const POLL: Duration = Duration::from_millis(25);

/// Why a lease could not be taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseError {
    /// Another live owner holds the file; the payload names it.
    Busy(String),
    Io(String),
}

impl std::fmt::Display for LeaseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy(owner) => write!(
                formatter,
                "the file is locked by another wind-pi instance ({owner}); nothing was written"
            ),
            Self::Io(reason) => write!(formatter, "could not lock the file: {reason}"),
        }
    }
}

impl std::error::Error for LeaseError {}

/// An acquired file lease. Dropping it removes the lock file.
#[derive(Debug)]
pub struct FileLease {
    lock_path: PathBuf,
    owner: String,
}

impl Drop for FileLease {
    fn drop(&mut self) {
        // Remove only a lock that still names this lease: a stale takeover may
        // have handed the file to a new owner.
        let still_ours = std::fs::read_to_string(&self.lock_path)
            .map(|content| content.split_whitespace().next() == Some(self.owner.as_str()))
            .unwrap_or(false);
        if still_ours {
            let _ = std::fs::remove_file(&self.lock_path);
        }
    }
}

/// Takes the cross-process lease for `target`, waiting up to [`TIMEOUT`].
pub async fn acquire(target: &Path) -> Result<FileLease, LeaseError> {
    acquire_with_timeout(target, TIMEOUT).await
}

/// Like [`acquire`], with an explicit wait. Tests use a short timeout; tools
/// use the default.
pub async fn acquire_with_timeout(
    target: &Path,
    timeout: Duration,
) -> Result<FileLease, LeaseError> {
    let lock_path = lock_path(target);
    let owner = std::process::id().to_string();
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(lease) = try_acquire(&lock_path, &owner)? {
            return Ok(lease);
        }
        if Instant::now() >= deadline {
            let current = std::fs::read_to_string(&lock_path)
                .unwrap_or_default()
                .split_whitespace()
                .next()
                .unwrap_or("unknown")
                .to_string();
            return Err(LeaseError::Busy(current));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Blocking variant of [`acquire_with_timeout`] for the synchronous write paths.
///
/// The memory store writes from a command handler with no `.await` in reach, so
/// it cannot use the async loop; the wait is bounded the same way, and a short
/// timeout is the caller's choice: refusing to write a note is a worse outcome
/// than writing it a little later than another instance expected.
pub fn acquire_blocking(target: &Path, timeout: Duration) -> Result<FileLease, LeaseError> {
    let lock_path = lock_path(target);
    let owner = std::process::id().to_string();
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(lease) = try_acquire(&lock_path, &owner)? {
            return Ok(lease);
        }
        if Instant::now() >= deadline {
            let current = std::fs::read_to_string(&lock_path)
                .unwrap_or_default()
                .split_whitespace()
                .next()
                .unwrap_or("unknown")
                .to_string();
            return Err(LeaseError::Busy(current));
        }
        std::thread::sleep(POLL);
    }
}

/// One non-blocking attempt: a fresh lock, or a stale one taken over.
fn try_acquire(lock_path: &Path, owner: &str) -> Result<Option<FileLease>, LeaseError> {
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock_path)
        {
            Ok(mut file) => {
                if let Err(error) = writeln!(file, "{owner} {}", crate::types::now_millis()) {
                    let _ = std::fs::remove_file(lock_path);
                    return Err(LeaseError::Io(error.to_string()));
                }
                return Ok(Some(FileLease {
                    lock_path: lock_path.to_path_buf(),
                    owner: owner.to_string(),
                }));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if !stale(lock_path) {
                    return Ok(None);
                }
                let observed = std::fs::read_to_string(lock_path).ok();
                // Another process may have taken over between the check and the
                // removal; only delete the lock we judged stale.
                if observed.is_some() && std::fs::read_to_string(lock_path).ok() == observed {
                    let _ = std::fs::remove_file(lock_path);
                }
                // Loop: the next create_new decides who wins the takeover.
            }
            Err(error) => return Err(LeaseError::Io(error.to_string())),
        }
    }
}

/// The lock file next to the target: `.<name>.wind-pi.lock`.
pub fn lock_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    target.with_file_name(format!(".{name}.wind-pi.lock"))
}

/// Whether the current lock file can be taken over.
fn stale(lock_path: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(lock_path) else {
        // Gone already: the next create_new decides.
        return true;
    };
    let pid = content
        .split_whitespace()
        .next()
        .and_then(|pid| pid.parse::<u32>().ok());
    match pid {
        Some(pid) => !process_alive(pid),
        None => std::fs::metadata(lock_path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .map(|age| age > STALE_AFTER)
            .unwrap_or(true),
    }
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    // Signal 0 runs the permission and existence checks without sending one.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut code = 0u32;
    let queried = unsafe { GetExitCodeProcess(handle, &mut code) } != 0;
    unsafe { CloseHandle(handle) };
    queried && code == STILL_ACTIVE as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target_dir(name: &str) -> PathBuf {
        crate::test_support::temp_dir(&format!("lock-{name}"))
    }

    #[tokio::test]
    async fn a_second_lease_waits_and_then_reports_the_owner() {
        let dir = target_dir("busy");
        let target = dir.join("a.txt");
        std::fs::write(&target, "a").unwrap();
        let first = acquire(&target).await.expect("first lease");
        let error = acquire_with_timeout(&target, Duration::from_millis(60))
            .await
            .expect_err("second lease must not succeed");
        assert!(
            matches!(&error, LeaseError::Busy(owner) if owner == &std::process::id().to_string()),
            "{error:?}"
        );
        drop(first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dropping_a_lease_removes_the_lock_file() {
        let dir = target_dir("drop");
        let target = dir.join("a.txt");
        std::fs::write(&target, "a").unwrap();
        let lock = lock_path(&target);
        let lease = acquire(&target).await.expect("lease");
        assert!(lock.exists());
        drop(lease);
        assert!(!lock.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_dead_owner_is_taken_over() {
        let dir = target_dir("stale");
        let target = dir.join("a.txt");
        std::fs::write(&target, "a").unwrap();
        // A pid that cannot be running: above every platform's maximum.
        std::fs::write(lock_path(&target), "4294967294 0\n").unwrap();
        let lease = acquire_with_timeout(&target, Duration::from_millis(200))
            .await
            .expect("stale lock is taken over");
        drop(lease);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_unparsable_young_lock_is_left_alone() {
        let dir = target_dir("unparsable");
        let target = dir.join("a.txt");
        std::fs::write(&target, "a").unwrap();
        std::fs::write(lock_path(&target), "garbage\n").unwrap();
        let error = acquire_with_timeout(&target, Duration::from_millis(80))
            .await
            .expect_err("a young unparsable lock is respected");
        assert!(matches!(error, LeaseError::Busy(_)), "{error:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_lock_file_sits_next_to_the_target() {
        let path = lock_path(Path::new("/work/src/main.rs"));
        assert_eq!(path, Path::new("/work/src/.main.rs.wind-pi.lock"));
    }
}
