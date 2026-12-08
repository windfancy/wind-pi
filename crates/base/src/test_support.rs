//! Shared helper for tests that need throwaway directories.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Creates a unique directory under the workspace `target/test-tmp`.
pub fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("test-tmp")
        .join(format!(
            "base-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
    std::fs::create_dir_all(&dir).expect("create test directory");
    dir
}
