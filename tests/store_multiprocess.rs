//! Several *processes* appending to one database.
//!
//! The in-process concurrency test in `src/session/sqlite.rs` covers threads;
//! this one covers what two `wind-pi` instances actually are: separate
//! processes with separate connections and separate WAL readers. Each child is
//! a rerun of this test binary with `WIND_PI_STORE_CHILD` set, so no product
//! code exists just for the test.

use std::path::{Path, PathBuf};
use std::process::Command;

use wind_pi::session::{
    EntryData, SESSION_VERSION, SessionEntry, SessionHeader, SessionStore, SqliteStore, StoreError,
};

const CHILD_ENV: &str = "WIND_PI_STORE_CHILD";

fn header(id: &str, cwd: &str) -> SessionHeader {
    SessionHeader {
        kind: "session".to_string(),
        version: SESSION_VERSION,
        id: id.to_string(),
        timestamp: "2026-01-01T00:00:00.000Z".to_string(),
        cwd: cwd.to_string(),
        parent_session: None,
        leaf_id: None,
    }
}

fn entry(id: &str) -> SessionEntry {
    SessionEntry {
        id: id.to_string(),
        parent_id: None,
        timestamp: "2026-01-01T00:00:01.000Z".to_string(),
        data: EntryData::Label {
            label: format!("label {id}"),
        },
    }
}

fn temp_dir(name: &str) -> PathBuf {
    // Cargo gives integration tests a writable directory inside `target/`;
    // the ambient TMP may be unwritable or on another volume.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("wind-pi-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `count` entries, retrying whenever another process wins the race.
fn append_many(db: &Path, id: &str, worker: usize, count: usize) {
    let store = SqliteStore::open(db).unwrap();
    for index in 0..count {
        let entry = entry(&format!("w{worker}-{index}"));
        loop {
            let version = store.load(&id.to_string()).unwrap().version;
            match store.append(&id.to_string(), &entry, version) {
                Ok(_) => break,
                Err(error)
                    if matches!(
                        error.downcast_ref::<StoreError>(),
                        Some(StoreError::Diverged { .. })
                    ) =>
                {
                    continue;
                }
                Err(error) => panic!("append failed: {error:#}"),
            }
        }
    }
}

/// The child half: runs only when the parent set the environment variable.
#[test]
fn child_appends() {
    let Ok(spec) = std::env::var(CHILD_ENV) else {
        return;
    };
    let mut parts = spec.split('|');
    let db = PathBuf::from(parts.next().expect("db"));
    let id = parts.next().expect("session").to_string();
    let worker: usize = parts.next().expect("worker").parse().unwrap();
    let count: usize = parts.next().expect("count").parse().unwrap();
    append_many(&db, &id, worker, count);
}

#[test]
fn child_writes_are_not_lost_across_eight_processes() {
    if std::env::var(CHILD_ENV).is_ok() {
        return; // this is the child; its work is in `child_appends`
    }
    let dir = temp_dir("multiprocess");
    let db = dir.join("sessions.db");
    let id = {
        let store = SqliteStore::open(&db).unwrap();
        store.create(&header("mp-1", "/work")).unwrap()
    };

    let children = 8;
    let per_child = 25;
    let binary = std::env::current_exe().unwrap();
    let mut running = Vec::new();
    for worker in 0..children {
        let spec = format!("{}|{id}|{worker}|{per_child}", db.display());
        let binary = binary.clone();
        running.push(std::thread::spawn(move || {
            let output = Command::new(&binary)
                .args([
                    "--exact",
                    "child_appends",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD_ENV, spec)
                .output()
                .expect("could not start the child");
            assert!(
                output.status.success(),
                "child failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }));
    }
    for handle in running {
        handle.join().unwrap();
    }

    let loaded = SqliteStore::open(&db).unwrap().load(&id).unwrap();
    assert_eq!(loaded.entries.len(), children * per_child);
    assert_eq!(loaded.version, (children * per_child) as u64);
    let unique: std::collections::HashSet<&str> = loaded
        .entries
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(unique.len(), children * per_child);
    let _ = std::fs::remove_dir_all(&dir);
}
