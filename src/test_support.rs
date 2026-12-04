//! Shared helpers for unit tests that need throwaway directories.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Creates a unique directory under `target/test-tmp` and returns its path.
///
/// Tests must not use the process temp directory: the environment may pass a
/// POSIX path that resolve to an unwritable drive root on Windows.
pub fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp")
        .join(format!(
            "{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
    std::fs::create_dir_all(&dir).expect("create test directory");
    dir
}
