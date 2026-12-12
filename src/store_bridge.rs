//! Adapts a `store` face back to the interface the session manager speaks.
//!
//! `SessionManager` is written against `SessionStore` (structured entries, a
//! header per session); a plugin answers the kernel's `StorePort` (JSONL lines,
//! header included in the data). This module is the one place those two meet,
//! so `store=wasm:<path>` can back real sessions instead of only filling a
//! registry slot.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;

use wind_pi_base::session::store::{InstanceRow as BaseInstance, SessionId, SessionStore};
use wind_pi_base::session::{
    SessionData as BaseData, SessionEntry, SessionHeader as BaseHeader,
    SessionSummary as BaseSummary, StoreError as BaseError,
};
use wind_pi_kern::ports::store::{
    InstanceRow as KernInstance, SessionHeader as KernHeader, SessionSummary as KernSummary,
    StoreError as KernError, StorePort,
};

/// A `SessionStore` backed by whichever component answers the `store` face.
pub struct PortSessionStore {
    port: Arc<dyn StorePort>,
}

impl PortSessionStore {
    pub fn new(port: Arc<dyn StorePort>) -> Self {
        Self { port }
    }
}

/// Maps the kernel's coarse error back to the one the session code branches on.
///
/// The kernel keeps three kinds; the base crate distinguishes more. Only
/// `NotFound` and the divergence case change control flow, so the rest fold
/// into `Corrupt` rather than pretending to be a retryable I/O failure.
fn to_base_error(id: &str, error: KernError) -> anyhow::Error {
    match error {
        KernError::NotFound => BaseError::NotFound(id.to_string()).into(),
        KernError::VersionConflict => BaseError::Diverged { remote_leaf: None }.into(),
        KernError::Io => BaseError::Corrupt(format!("{id}: the store face failed")).into(),
    }
}

fn to_kern_header(header: &BaseHeader) -> KernHeader {
    KernHeader {
        kind: header.kind.clone(),
        version: header.version,
        id: header.id.clone(),
        timestamp: header.timestamp.clone(),
        cwd: header.cwd.clone(),
        parent_session: header.parent_session.clone(),
    }
}

fn to_base_header(header: KernHeader, leaf: Option<String>) -> BaseHeader {
    BaseHeader {
        kind: header.kind,
        version: header.version,
        id: header.id,
        timestamp: header.timestamp,
        cwd: header.cwd,
        parent_session: header.parent_session,
        leaf_id: leaf,
    }
}

/// Parses the lines a store returns. A line that does not parse is a corrupt
/// session, not something to skip: silently dropping an entry would fork the
/// tree without telling anyone.
fn parse_entries(id: &str, lines: Vec<String>) -> Result<Vec<SessionEntry>> {
    lines
        .into_iter()
        .map(|line| {
            serde_json::from_str::<SessionEntry>(&line)
                .map_err(|error| BaseError::Corrupt(format!("{id}: {error}")).into())
        })
        .collect()
}

impl SessionStore for PortSessionStore {
    fn create(&self, header: &BaseHeader) -> Result<SessionId> {
        self.port
            .create(&to_kern_header(header))
            .map_err(|error| to_base_error(&header.id, error))
    }

    fn load(&self, id: &SessionId) -> Result<BaseData> {
        let data = self
            .port
            .load(id.as_str())
            .map_err(|error| to_base_error(id, error))?;
        Ok(BaseData {
            header: to_base_header(data.header, data.leaf),
            entries: parse_entries(id, data.entries)?,
            version: data.version,
        })
    }

    fn append(&self, id: &SessionId, entry: &SessionEntry, expect_version: u64) -> Result<u64> {
        // The port stores the line as written, so the encoding must match what
        // the JSONL backend produces byte for byte.
        let line = serde_json::to_string(entry)
            .map_err(|error| anyhow::anyhow!("{id}: cannot encode the entry: {error}"))?;
        self.port
            .append(id.as_str(), &line, expect_version)
            .map_err(|error| to_base_error(id, error))
    }

    fn set_leaf(&self, id: &SessionId, leaf: Option<&str>, expect_version: u64) -> Result<u64> {
        self.port
            .set_leaf(id.as_str(), leaf, expect_version)
            .map_err(|error| to_base_error(id, error))
    }

    fn list(&self, cwd: &str) -> Result<Vec<BaseSummary>> {
        let rows: Vec<KernSummary> = self
            .port
            .list(cwd)
            .map_err(|error| to_base_error(cwd, error))?;
        Ok(rows
            .into_iter()
            .map(|row| BaseSummary {
                // The port identifies a session by id; there is no per-session
                // path to show, so the id doubles as the handle.
                path: PathBuf::from(&row.id),
                label: row.label,
                id: row.id,
                name: row.name,
                messages: row.messages as usize,
                modified_ms: row.updated_at,
            })
            .collect())
    }

    fn last(&self, cwd: &str) -> Result<Option<SessionId>> {
        let mut rows = self.list(cwd)?;
        // The port returns the backend's order; pick by modification time so a
        // backend that lists alphabetically still answers "the last one".
        rows.sort_by_key(|row| std::cmp::Reverse(row.modified_ms));
        Ok(rows.into_iter().next().map(|row| row.id))
    }

    fn find(&self, cwd: &str, reference: &str) -> Result<SessionId> {
        let rows = self.list(cwd)?;
        if let Some(exact) = rows.iter().find(|row| row.id == reference) {
            return Ok(exact.id.clone());
        }
        let matches: Vec<&BaseSummary> = rows
            .iter()
            .filter(|row| row.id.starts_with(reference))
            .collect();
        match matches.len() {
            1 => Ok(matches[0].id.clone()),
            0 => Err(BaseError::NotFound(reference.to_string()).into()),
            _ => Err(
                BaseError::Corrupt(format!("session reference `{reference}` is ambiguous")).into(),
            ),
        }
    }

    fn delete(&self, id: &SessionId) -> Result<()> {
        self.port
            .delete(id.as_str())
            .map_err(|error| to_base_error(id, error))
    }

    fn location(&self, _id: &SessionId) -> Option<PathBuf> {
        // The port has no per-session location: a component may keep sessions
        // anywhere or nowhere.
        None
    }

    fn export_jsonl(&self, id: &SessionId) -> Result<String> {
        let data = self
            .port
            .load(id.as_str())
            .map_err(|error| to_base_error(id, error))?;
        // The header is the first line of an export, exactly as the JSONL
        // backend writes it.
        let header = BaseHeader {
            kind: data.header.kind,
            version: data.header.version,
            id: data.header.id,
            timestamp: data.header.timestamp,
            cwd: data.header.cwd,
            parent_session: data.header.parent_session,
            leaf_id: data.leaf,
        };
        let mut out = serde_json::to_string(&header)?;
        for line in data.entries {
            out.push('\n');
            out.push_str(&line);
        }
        out.push('\n');
        Ok(out)
    }

    fn instances(&self) -> Result<Vec<BaseInstance>> {
        let rows: Vec<KernInstance> = self.port.instances();
        // The two shapes answer different questions, so this is honest about
        // what it cannot see rather than inventing counts.
        Ok(rows
            .into_iter()
            .map(|row| BaseInstance {
                instance: row.owner,
                last_seen_ms: row.heartbeat,
                sessions: 0,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use wind_pi_kern::ports::store::{
        SessionData as KernData, SessionHeader as KernHeader, SessionSummary as KernSummary,
    };

    /// A store face held in memory, so the bridge can be tested without wasm.
    #[derive(Default)]
    struct MemoryStore {
        sessions: Mutex<std::collections::BTreeMap<String, KernData>>,
    }

    impl StorePort for MemoryStore {
        fn create(&self, header: &KernHeader) -> Result<String, KernError> {
            let mut sessions = self.sessions.lock().unwrap();
            if sessions.contains_key(&header.id) {
                return Err(KernError::Io);
            }
            sessions.insert(
                header.id.clone(),
                KernData {
                    header: header.clone(),
                    entries: Vec::new(),
                    leaf: None,
                    version: 0,
                },
            );
            Ok(header.id.clone())
        }

        fn load(&self, id: &str) -> Result<KernData, KernError> {
            self.sessions
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .ok_or(KernError::NotFound)
        }

        fn append(&self, id: &str, entry: &str, expect: u64) -> Result<u64, KernError> {
            let mut sessions = self.sessions.lock().unwrap();
            let data = sessions.get_mut(id).ok_or(KernError::NotFound)?;
            if data.version != expect {
                return Err(KernError::VersionConflict);
            }
            data.entries.push(entry.to_string());
            data.version += 1;
            Ok(data.version)
        }

        fn set_leaf(&self, id: &str, leaf: Option<&str>, expect: u64) -> Result<u64, KernError> {
            let mut sessions = self.sessions.lock().unwrap();
            let data = sessions.get_mut(id).ok_or(KernError::NotFound)?;
            if data.version != expect {
                return Err(KernError::VersionConflict);
            }
            data.leaf = leaf.map(str::to_string);
            data.version += 1;
            Ok(data.version)
        }

        fn list(&self, _cwd: &str) -> Result<Vec<KernSummary>, KernError> {
            Ok(self
                .sessions
                .lock()
                .unwrap()
                .iter()
                .map(|(id, data)| KernSummary {
                    id: id.clone(),
                    label: id.clone(),
                    name: None,
                    messages: data.entries.len() as u64,
                    updated_at: data.version,
                })
                .collect())
        }

        fn delete(&self, id: &str) -> Result<(), KernError> {
            self.sessions
                .lock()
                .unwrap()
                .remove(id)
                .map(|_| ())
                .ok_or(KernError::NotFound)
        }

        fn instances(&self) -> Vec<KernInstance> {
            Vec::new()
        }
    }

    fn sid(value: &str) -> SessionId {
        value.to_string()
    }

    fn header() -> BaseHeader {
        BaseHeader {
            kind: "session".to_string(),
            version: 4,
            id: "s1".to_string(),
            timestamp: "2026-12-10T00:00:00Z".to_string(),
            cwd: "/w".to_string(),
            parent_session: None,
            leaf_id: None,
        }
    }

    fn entry(id: &str) -> SessionEntry {
        serde_json::from_str(&format!(
            r#"{{"id":"{id}","parentId":null,"timestamp":"t","type":"label","label":"{id}"}}"#
        ))
        .unwrap()
    }

    #[test]
    fn the_bridge_round_trips_a_session() {
        let port: Arc<dyn StorePort> = Arc::new(MemoryStore::default());
        let store = PortSessionStore::new(port);
        store.create(&header()).expect("create");

        let first = store.append(&sid("s1"), &entry("e1"), 0).expect("append");
        assert_eq!(first, 1);
        let data = store.load(&sid("s1")).expect("load");
        assert_eq!(data.header.cwd, "/w");
        assert_eq!(data.entries.len(), 1);

        assert_eq!(store.last("/w").expect("last"), Some("s1".to_string()));
        assert_eq!(store.find("/w", "s").expect("find"), "s1".to_string());

        let export = store.export_jsonl(&sid("s1")).expect("export");
        let mut lines = export.lines();
        let parsed: BaseHeader = serde_json::from_str(lines.next().expect("header")).unwrap();
        assert_eq!(parsed.id, "s1");
        assert_eq!(lines.count(), 1);

        store.delete(&sid("s1")).expect("delete");
        assert!(store.load(&sid("s1")).is_err());
    }

    #[test]
    fn a_session_runs_on_a_real_component() {
        let path = std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/wt.store-plugin.wasm"
        ));
        let port = wind_pi_host::wasm::faces::load_store_port(path).expect("load the component");
        let store = PortSessionStore::new(port);

        store.create(&header()).expect("create");
        let first = store.append(&sid("s1"), &entry("e1"), 0).expect("append");
        assert_eq!(first, 1);
        let second = store.append(&sid("s1"), &entry("e2"), 1).expect("append");
        assert_eq!(second, 2);

        let data = store.load(&sid("s1")).expect("load");
        assert_eq!(data.header.cwd, "/w");
        assert_eq!(data.header.timestamp, "2026-12-10T00:00:00Z");
        assert_eq!(data.entries.len(), 2);
        assert_eq!(data.version, 2);

        let rows = store.list("/w").expect("list");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].messages, 2);

        let export = store.export_jsonl(&sid("s1")).expect("export");
        let mut lines = export.lines();
        let parsed: BaseHeader = serde_json::from_str(lines.next().expect("header")).unwrap();
        assert_eq!(parsed.id, "s1");
        assert_eq!(lines.count(), 2);

        assert!(matches!(
            store
                .append(&sid("s1"), &entry("e3"), 0)
                .unwrap_err()
                .downcast_ref::<BaseError>(),
            Some(BaseError::Diverged { .. })
        ));
    }

    #[test]
    fn a_stale_write_is_reported_as_diverged() {
        let port: Arc<dyn StorePort> = Arc::new(MemoryStore::default());
        let store = PortSessionStore::new(port);
        store.create(&header()).expect("create");
        store.append(&sid("s1"), &entry("e1"), 0).expect("append");
        let error = store
            .append(&sid("s1"), &entry("e2"), 0)
            .expect_err("stale");
        assert!(matches!(
            error.downcast_ref::<BaseError>(),
            Some(BaseError::Diverged { .. })
        ));
    }
}
