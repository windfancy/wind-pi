//! Benchmarks for the three costs a session store adds: process start, one
//! append, and listing a directory with ten thousand sessions.
//!
//! Ignored by default so `cargo test` stays fast; run them in release mode:
//!
//! ```bash
//! cargo test --release --test bench -- --ignored --nocapture
//! cargo test --release --test bench -- --ignored --nocapture
//! ```
//!
//! They print p50/p99 instead of asserting a threshold: wall-clock budgets on
//! a shared CI runner fail for reasons that have nothing to do with the change.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use wind_pi::session::sqlite::SqliteStore;
use wind_pi::session::store::SessionStore;
use wind_pi::session::{EntryData, SESSION_VERSION, SessionEntry, SessionHeader};

const STAMP: &str = "2026-01-01T00:00:00.000Z";

fn header(id: &str, cwd: &str) -> SessionHeader {
    SessionHeader {
        kind: "session".to_string(),
        version: SESSION_VERSION,
        id: id.to_string(),
        timestamp: STAMP.to_string(),
        cwd: cwd.to_string(),
        parent_session: None,
        leaf_id: None,
    }
}

fn label(id: &str, parent: Option<&str>) -> SessionEntry {
    SessionEntry {
        id: id.to_string(),
        parent_id: parent.map(str::to_string),
        timestamp: STAMP.to_string(),
        data: EntryData::Label {
            label: "bench".to_string(),
        },
    }
}

fn report(name: &str, samples: &mut [Duration]) {
    samples.sort_unstable();
    let percentile = |p: f64| samples[((samples.len() - 1) as f64 * p).round() as usize];
    let total: Duration = samples.iter().sum();
    println!(
        "{name}: n={} p50={:?} p99={:?} mean={:?}",
        samples.len(),
        percentile(0.50),
        percentile(0.99),
        total / samples.len() as u32
    );
}

/// A throwaway directory under `target/bench`.
///
/// The process temp directory is not usable here: on Windows this environment
/// points it at a path the test cannot open.
fn bench_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("bench")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create bench directory");
    dir
}

#[test]
#[ignore = "benchmark"]
fn startup_latency() {
    let binary = env!("CARGO_BIN_EXE_wind-pi");
    let mut samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let start = Instant::now();
        let output = std::process::Command::new(binary)
            .arg("--version")
            .output()
            .expect("run the binary");
        samples.push(start.elapsed());
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    report("startup", &mut samples);
}

#[test]
#[ignore = "benchmark"]
fn append_p99() {
    let dir = bench_dir("append");
    let store = SqliteStore::open(dir.join("sessions.db")).expect("open store");
    let cwd = dir.to_string_lossy().to_string();
    let id = store.create(&header("bench-append", &cwd)).expect("create");
    let mut version = 0;
    let mut parent: Option<String> = None;
    let mut samples = Vec::with_capacity(500);
    for index in 0..500 {
        let entry = label(&format!("e{index:04}"), parent.as_deref());
        let start = Instant::now();
        version = store.append(&id, &entry, version).expect("append");
        samples.push(start.elapsed());
        parent = Some(entry.id);
    }
    report("append", &mut samples);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "benchmark"]
fn list_over_ten_thousand_sessions() {
    let dir = bench_dir("list");
    let store = SqliteStore::open(dir.join("sessions.db")).expect("open store");
    let cwd = dir.to_string_lossy().to_string();
    for index in 0..10_000 {
        let id = store
            .create(&header(&format!("bench-{index:05}"), &cwd))
            .expect("create");
        store.append(&id, &label("e0", None), 0).expect("append");
    }

    let start = Instant::now();
    let sessions = store.list(&cwd).expect("list");
    let elapsed = start.elapsed();
    assert_eq!(sessions.len(), 10_000);
    println!("list(10000): {elapsed:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
