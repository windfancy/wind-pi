//! The cross-process half of the write lock: a second process holds the lease,
//! and this one must report `Busy` instead of writing between another
//! instance's read and replace.
//!
//! The child is this same test binary, re-run with `--exact child_holds_the_lease`
//! so it does nothing but take the lease and wait.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use wind_pi::lock::{LeaseError, acquire_with_timeout};

const CHILD_ENV: &str = "WIND_PI_LEASE_CHILD";

/// Runs only in the child process; a no-op in a normal test run.
#[test]
fn child_holds_the_lease() {
    let Ok(target) = std::env::var(CHILD_ENV) else {
        return;
    };
    let target = PathBuf::from(target);
    let ready = target.with_extension("ready");
    let runtime = tokio::runtime::Runtime::new().expect("child runtime");
    runtime.block_on(async {
        let lease = acquire_with_timeout(&target, Duration::from_secs(5))
            .await
            .expect("child lease");
        std::fs::write(&ready, "ready").expect("ready marker");
        // Long enough for the parent to try and fail.
        tokio::time::sleep(Duration::from_secs(2)).await;
        drop(lease);
    });
}

#[test]
fn another_process_blocks_the_lease() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp")
        .join(format!("file-lease-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("lease directory");
    let target = dir.join("note.txt");
    std::fs::write(&target, "original").expect("target file");
    let ready = target.with_extension("ready");

    let mut child = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", "child_holds_the_lease", "--nocapture"])
        .env(CHILD_ENV, &target)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "the child never took the lease");
        assert!(
            child.try_wait().expect("child status").is_none(),
            "the child exited before taking the lease"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let runtime = tokio::runtime::Runtime::new().expect("parent runtime");
    let error = runtime
        .block_on(acquire_with_timeout(&target, Duration::from_millis(300)))
        .expect_err("the lease is held by the child");
    match error {
        LeaseError::Busy(owner) => {
            let child_pid = child.id().to_string();
            assert_eq!(owner, child_pid, "the lock names its owner");
        }
        other => panic!("expected Busy, got {other:?}"),
    }
    // The file the child guarded is untouched.
    assert_eq!(
        std::fs::read_to_string(&target).expect("target file"),
        "original"
    );

    child.wait().expect("child exits");
    let lease = runtime
        .block_on(acquire_with_timeout(&target, Duration::from_secs(2)))
        .expect("the lease is free after the owner exits");
    drop(lease);
    let _ = std::fs::remove_dir_all(&dir);
}
