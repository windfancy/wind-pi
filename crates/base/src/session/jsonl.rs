//! The JSONL backend: one append-only file per session, a directory as index.
//!
//! Written for portability and inspection, not for concurrency: the file
//! format has no compare-and-swap, so a second writer is detected only as a
//! leaf that no longer matches. Use the SQLite backend when several instances
//! may continue the same session.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};

use super::store::{SessionData, SessionId, SessionStore, StoreError};
use super::{
    SessionEntry, SessionHeader, SessionSummary, branch_of, file_stamp, messages_of, read_session,
    session_name, short_id, slug,
};

pub struct JsonlStore {
    dir: PathBuf,
    /// id to path, so an append does not rescan the directory.
    paths: Mutex<HashMap<SessionId, PathBuf>>,
    /// Serialises the two write shapes (append, header rewrite) inside this
    /// process. Cross-process exclusion is the caller's lease, not this lock.
    writes: Mutex<()>,
}

impl JsonlStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            paths: Mutex::new(HashMap::new()),
            writes: Mutex::new(()),
        }
    }

    pub fn directory(&self) -> &Path {
        &self.dir
    }

    fn resolve(&self, id: &SessionId) -> Result<PathBuf> {
        if let Some(path) = self
            .paths
            .lock()
            .expect("jsonl path cache")
            .get(id)
            .cloned()
        {
            return Ok(path);
        }
        let path = self
            .scan(id)?
            .ok_or_else(|| StoreError::NotFound(id.clone()))?;
        self.paths
            .lock()
            .expect("jsonl path cache")
            .insert(id.clone(), path.clone());
        Ok(path)
    }

    fn scan(&self, id: &SessionId) -> Result<Option<PathBuf>> {
        if !self.dir.is_dir() {
            return Ok(None);
        }
        for item in std::fs::read_dir(&self.dir)? {
            let path = item?.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
                continue;
            }
            if super::read_header(&path).is_some_and(|header| header.id == *id) {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    fn path_of(&self, id: &SessionId) -> Option<PathBuf> {
        self.resolve(id).ok()
    }
}

impl SessionStore for JsonlStore {
    fn create(&self, header: &SessionHeader) -> Result<SessionId> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("could not create {}", self.dir.display()))?;
        let mut line =
            serde_json::to_string(header).context("could not encode the session header")?;
        line.push('\n');
        // `create_new` is the only primitive that cannot truncate a file
        // another instance just made: the stamp has second resolution, so two
        // instances starting together would otherwise share a name.
        let mut collisions = 0u32;
        let path = loop {
            let suffix = if collisions == 0 {
                String::new()
            } else {
                format!("-{}", short_id())
            };
            let path = self.dir.join(format!(
                "{}_{}{}.jsonl",
                file_stamp(),
                slug(&header.id),
                suffix
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(line.as_bytes())
                        .with_context(|| format!("could not write {}", path.display()))?;
                    break path;
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::AlreadyExists && collisions < 3 =>
                {
                    collisions += 1;
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("could not create {}", path.display()));
                }
            }
        };
        self.paths
            .lock()
            .expect("jsonl path cache")
            .insert(header.id.clone(), path);
        Ok(header.id.clone())
    }

    fn load(&self, id: &SessionId) -> Result<SessionData> {
        let path = self.resolve(id)?;
        let (header, entries) = read_session(&path)?;
        Ok(SessionData {
            header,
            entries,
            // The file format carries no version; the leaf comparison is the
            // only signal, and the caller reads that from `header.leaf_id`.
            version: 0,
        })
    }

    fn append(&self, id: &SessionId, entry: &SessionEntry, _expect_version: u64) -> Result<u64> {
        let path = self.resolve(id)?;
        let _writing = self.writes.lock().expect("jsonl write lock");
        // One `write_all` for the whole line, newline included: `writeln!`
        // formats in two pieces, which lets a second process append between
        // them and merge both lines into one.
        let mut line = serde_json::to_string(entry).context("could not encode a session entry")?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .append(true)
            .open(&path)
            .with_context(|| format!("could not append to {}", path.display()))?;
        file.write_all(line.as_bytes())
            .with_context(|| format!("could not append to {}", path.display()))?;
        Ok(0)
    }

    fn set_leaf(&self, id: &SessionId, leaf: Option<&str>, _expect_version: u64) -> Result<u64> {
        let path = self.resolve(id)?;
        let _writing = self.writes.lock().expect("jsonl write lock");
        let (mut header, entries) = read_session(&path)?;
        header.leaf_id = leaf.map(str::to_string);
        let mut text = serde_json::to_string(&header).context("could not encode the header")?;
        text.push('\n');
        for entry in &entries {
            text.push_str(
                &serde_json::to_string(entry).context("could not encode a session entry")?,
            );
            text.push('\n');
        }
        // A per-write suffix: two sessions rewriting at once (a fork and a
        // checkout) would otherwise share one temp path and clobber it.
        let temp = path.with_extension(format!("jsonl.{}.tmp", short_id()));
        std::fs::write(&temp, text)
            .with_context(|| format!("could not write {}", temp.display()))?;
        std::fs::rename(&temp, &path)
            .with_context(|| format!("could not replace {}", path.display()))?;
        Ok(0)
    }

    fn list(&self, cwd: &str) -> Result<Vec<SessionSummary>> {
        if !self.dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut summaries = Vec::new();
        for item in std::fs::read_dir(&self.dir)? {
            let item = item?;
            let path = item.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
                continue;
            }
            let modified_ms = item
                .metadata()
                .ok()
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or_default();
            let Ok((header, entries)) = read_session(&path) else {
                continue;
            };
            if header.cwd != cwd {
                continue;
            }
            let branch = branch_of(
                &entries,
                header
                    .leaf_id
                    .as_deref()
                    .or_else(|| entries.last().map(|entry| entry.id.as_str())),
            );
            let label = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| header.id.clone());
            summaries.push(SessionSummary {
                path,
                label,
                id: header.id.clone(),
                name: session_name(&branch),
                messages: messages_of(&branch).len(),
                modified_ms,
            });
        }
        summaries.sort_by_key(|summary| std::cmp::Reverse(summary.modified_ms));
        Ok(summaries)
    }

    fn last(&self, cwd: &str) -> Result<Option<SessionId>> {
        Ok(self.list(cwd)?.into_iter().next().map(|summary| summary.id))
    }

    fn find(&self, cwd: &str, reference: &str) -> Result<SessionId> {
        let direct = Path::new(reference);
        if direct.is_file()
            && let Some(header) = super::read_header(direct)
        {
            return Ok(header.id);
        }
        for summary in self.list(cwd)? {
            // A reference is an id prefix, but the file name carries the start
            // time, so `--session 2026-01-01_09-30` must keep working.
            let name_hit = summary
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(reference));
            if summary.id.starts_with(reference) || summary.id.contains(reference) || name_hit {
                return Ok(summary.id);
            }
        }
        Err(StoreError::NotFound(reference.to_string()).into())
    }

    fn delete(&self, id: &SessionId) -> Result<()> {
        let path = self.resolve(id)?;
        std::fs::remove_file(&path)
            .with_context(|| format!("could not delete {}", path.display()))?;
        self.paths.lock().expect("jsonl path cache").remove(id);
        Ok(())
    }

    fn location(&self, id: &SessionId) -> Option<PathBuf> {
        self.path_of(id)
    }

    fn export_jsonl(&self, id: &SessionId) -> Result<String> {
        let path = self.resolve(id)?;
        std::fs::read_to_string(&path).with_context(|| format!("could not read {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::store::StoreError;
    use crate::session::{EntryData, SESSION_VERSION};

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

    fn entry(id: &str, parent: Option<&str>) -> SessionEntry {
        SessionEntry {
            id: id.to_string(),
            parent_id: parent.map(str::to_string),
            timestamp: "2026-01-01T00:00:01.000Z".to_string(),
            data: EntryData::Label {
                label: format!("label {id}"),
            },
        }
    }

    #[test]
    fn create_then_load_round_trips() {
        let dir = crate::test_support::temp_dir("jsonl-store-round-trip");
        let store = JsonlStore::new(&dir);
        let id = store.create(&header("abc-1", "/work")).unwrap();
        let loaded = store.load(&id).unwrap();
        assert_eq!(loaded.header.id, "abc-1");
        assert_eq!(loaded.header.cwd, "/work");
        assert!(loaded.entries.is_empty());
        assert_eq!(loaded.version, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_keeps_order_and_survives_reload() {
        let dir = crate::test_support::temp_dir("jsonl-store-append");
        let store = JsonlStore::new(&dir);
        let id = store.create(&header("abc-2", "/work")).unwrap();
        store.append(&id, &entry("e1", None), 0).unwrap();
        store.append(&id, &entry("e2", Some("e1")), 0).unwrap();

        let reloaded = JsonlStore::new(&dir).load(&id).unwrap();
        assert_eq!(
            reloaded
                .entries
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["e1", "e2"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_leaf_persists_the_checkout_marker() {
        let dir = crate::test_support::temp_dir("jsonl-store-leaf");
        let store = JsonlStore::new(&dir);
        let id = store.create(&header("abc-3", "/work")).unwrap();
        store.append(&id, &entry("e1", None), 0).unwrap();
        store.append(&id, &entry("e2", Some("e1")), 0).unwrap();
        store.set_leaf(&id, Some("e1"), 0).unwrap();
        assert_eq!(
            JsonlStore::new(&dir).load(&id).unwrap().header.leaf_id,
            Some("e1".to_string())
        );
        store.set_leaf(&id, None, 0).unwrap();
        assert_eq!(
            JsonlStore::new(&dir).load(&id).unwrap().header.leaf_id,
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_the_session() {
        let dir = crate::test_support::temp_dir("jsonl-store-delete");
        let store = JsonlStore::new(&dir);
        let id = store.create(&header("abc-4", "/work")).unwrap();
        store.delete(&id).unwrap();
        assert!(store.load(&id).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_matches_id_prefix_and_file_name() {
        let dir = crate::test_support::temp_dir("jsonl-store-find");
        let store = JsonlStore::new(&dir);
        let id = store.create(&header("abcdef-5", "/work")).unwrap();
        assert_eq!(store.find("/work", "abc").unwrap(), id);
        assert_eq!(store.find("/work", "abcdef-5").unwrap(), id);
        let file_name = store.location(&id).unwrap();
        let stem = file_name.file_name().unwrap().to_str().unwrap();
        assert_eq!(store.find("/work", &stem[..10]).unwrap(), id);
        // Pickers hand back the full path; `load` only resolves ids, so `find`
        // is the one place a path can be turned into an id.
        assert_eq!(
            store.find("/work", file_name.to_str().unwrap()).unwrap(),
            id
        );
        assert!(store.find("/work", "nope").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_filters_by_cwd() {
        let dir = crate::test_support::temp_dir("jsonl-store-list");
        let store = JsonlStore::new(&dir);
        store.create(&header("abc-6", "/work")).unwrap();
        store.create(&header("abc-7", "/other")).unwrap();
        let listed = store.list("/work").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "abc-6");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_jsonl_is_the_stored_text() {
        let dir = crate::test_support::temp_dir("jsonl-store-export");
        let store = JsonlStore::new(&dir);
        let id = store.create(&header("abc-8", "/work")).unwrap();
        store.append(&id, &entry("e1", None), 0).unwrap();
        let text = store.export_jsonl(&id).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.lines().nth(1).unwrap().contains("\"e1\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_session_reports_not_found() {
        let dir = crate::test_support::temp_dir("jsonl-store-missing");
        let store = JsonlStore::new(&dir);
        let error = store.load(&"ghost".to_string()).unwrap_err();
        let typed = error.downcast_ref::<StoreError>().cloned();
        assert_eq!(typed, Some(StoreError::NotFound("ghost".to_string())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
