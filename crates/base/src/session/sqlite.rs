//! The SQLite backend: one database file, WAL, optimistic concurrency.
//!
//! The entry tree has the same shape the JSONL backend stores — `entries`
//! keeps the payload exactly as it appears on a JSONL line, and the header is
//! kept verbatim — so export and import are loss-free and the two backends can
//! be compared field by field. What SQLite adds is what a file cannot: several
//! instances may append to one session, with `sessions.version` deciding who
//! wins instead of a leaf that silently disagrees.
//!
//! Every write is one short `BEGIN IMMEDIATE` transaction. Waiting is bounded
//! by `busy_timeout`; there is no path that blocks forever.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::store::{SessionData, SessionId, SessionStore, StoreError};
use super::{SessionEntry, SessionHeader, SessionSummary};

/// Seconds a writer waits for another process's transaction.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long an instance stays visible in `/session instances` after its last write.
const INSTANCE_TTL_MS: i64 = 5 * 60 * 1000;

/// The schema this build writes and expects.
const SCHEMA_VERSION: i64 = 3;

pub struct SqliteStore {
    conn: Mutex<Connection>,
    path: PathBuf,
    /// This process's entry in `events`; several instances share the file.
    instance: String,
}

impl SqliteStore {
    /// Opens (or creates) the database and applies the schema.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        // Serialized per process: two threads racing the WAL handshake can
        // leave one of them holding a stale `-shm` view, which SQLite then
        // reports as "attempt to write a readonly database" on the next write.
        static OPENING: Mutex<()> = Mutex::new(());
        let _opening = OPENING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // SQLite's Windows VFS refuses a path that mixes separators
        // (`D:/work\sessions.db`, which is exactly what `session_dir.join`
        // produces when `--session-dir` uses forward slashes). Rebuilding the
        // path from its components uses the platform separator throughout.
        let source = path.as_ref();
        let mut path = PathBuf::new();
        for component in source.components() {
            path.push(component);
        }
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        let conn = Connection::open(&path)
            .with_context(|| format!("could not open {}", path.display()))?;
        // WAL is what lets readers and one writer coexist across processes;
        // NORMAL is the durability a session log needs (a crash may lose the
        // last commit, never corrupt the file).
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .context("could not enable WAL")?;
        if !mode.eq_ignore_ascii_case("wal") {
            anyhow::bail!("could not enable WAL on {} (mode {mode})", path.display());
        }
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let store = Self {
            conn: Mutex::new(conn),
            path,
            instance: new_instance_id(),
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn database(&self) -> &Path {
        &self.path
    }

    /// This process's id in the `events` table, for `/session instances`.
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// Appends one `events` row for this instance.
    fn write_event(&self, id: &SessionId, kind: &str, payload: Option<&str>) -> Result<()> {
        let mut conn = self.connection();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        record_event(&tx, id, &self.instance, kind, now_millis() as i64, payload)?;
        tx.commit()?;
        Ok(())
    }

    /// Inserts a whole session in one transaction.
    ///
    /// Returns `false` when the id already exists, so importing the same
    /// directory twice is safe. `updated_ms` is the source's modified time, so
    /// the listing keeps the order it had on disk.
    pub fn import(
        &self,
        header: &SessionHeader,
        entries: &[SessionEntry],
        updated_ms: u64,
    ) -> Result<bool> {
        let mut conn = self.connection();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let header_json = serde_json::to_string(header)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO sessions
                (id, version, cwd, created_at, updated_at, parent_id, header_json,
                 entry_count, message_count)
             VALUES (?1, 0, ?2, ?3, ?3, ?4, ?5, ?6, ?7)",
            params![
                header.id,
                header.cwd,
                updated_ms as i64,
                header.parent_session,
                header_json,
                entries.len() as i64,
                entries
                    .iter()
                    .filter(|entry| is_counted_message(&entry.data))
                    .count() as i64
            ],
        )?;
        if inserted == 0 {
            return Ok(false);
        }
        for (seq, entry) in entries.iter().enumerate() {
            tx.execute(
                "INSERT INTO entries (session_id, seq, id, parent_id, timestamp, kind, data_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    header.id,
                    seq as i64,
                    entry.id,
                    entry.parent_id,
                    entry.timestamp,
                    super::entry_kind(&entry.data),
                    serde_json::to_string(&entry.data)?
                ],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    fn connection(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().expect("sqlite connection lock")
    }

    fn migrate(&self) -> Result<()> {
        let conn = self.connection();
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS sessions (
                id            TEXT PRIMARY KEY,
                version       INTEGER NOT NULL DEFAULT 0,
                cwd           TEXT NOT NULL,
                created_at    INTEGER NOT NULL,
                updated_at    INTEGER NOT NULL,
                name          TEXT,
                parent_id     TEXT,
                leaf_id       TEXT,
                header_json   TEXT NOT NULL,
                entry_count   INTEGER NOT NULL DEFAULT 0,
                message_count INTEGER NOT NULL DEFAULT 0,
                owner_token   TEXT
            );
            CREATE INDEX IF NOT EXISTS sessions_by_cwd
                ON sessions(cwd, updated_at DESC);
            CREATE TABLE IF NOT EXISTS entries (
                session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                seq         INTEGER NOT NULL,
                id          TEXT NOT NULL,
                parent_id   TEXT,
                timestamp   TEXT NOT NULL,
                kind        TEXT NOT NULL,
                data_json   TEXT NOT NULL,
                PRIMARY KEY (session_id, seq)
            );
            CREATE INDEX IF NOT EXISTS entries_by_id ON entries(session_id, id);
            CREATE TABLE IF NOT EXISTS events (
                seq         INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id  TEXT,
                instance    TEXT NOT NULL,
                kind        TEXT NOT NULL,
                created_at  INTEGER NOT NULL,
                payload     TEXT
            );
            CREATE INDEX IF NOT EXISTS events_by_time ON events(created_at DESC);
            "#,
        )?;
        // A database written before `owner_token` existed cannot be altered by
        // `CREATE TABLE IF NOT EXISTS`, so the column is added explicitly.
        if !has_column(&conn, "sessions", "owner_token")? {
            conn.execute("ALTER TABLE sessions ADD COLUMN owner_token TEXT", [])?;
        }
        // v3 adds the takeover payload: the holder a request names, or the
        // request a takeover_answer answers.
        if !has_column(&conn, "events", "payload")? {
            conn.execute("ALTER TABLE events ADD COLUMN payload TEXT", [])?;
        }
        let current: Option<i64> = conn
            .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
            .optional()?;
        match current {
            None => {
                conn.execute(
                    "INSERT INTO schema_version (version) VALUES (?1)",
                    params![SCHEMA_VERSION],
                )?;
            }
            Some(version) if version > SCHEMA_VERSION => {
                anyhow::bail!(
                    "{} was written by a newer wind-pi (schema {version}, this build reads {SCHEMA_VERSION})",
                    self.path.display()
                );
            }
            Some(version) => {
                if version < SCHEMA_VERSION {
                    conn.execute(
                        "UPDATE schema_version SET version = ?1",
                        params![SCHEMA_VERSION],
                    )?;
                }
            }
        }
        Ok(())
    }
}

impl SessionStore for SqliteStore {
    fn create(&self, header: &SessionHeader) -> Result<SessionId> {
        let conn = self.connection();
        let now = now_millis() as i64;
        // The header is stored verbatim so export reproduces the JSONL header
        // byte for byte; the columns beside it exist for querying only.
        let header_json = serde_json::to_string(header)?;
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO sessions
                (id, version, cwd, created_at, updated_at, parent_id, header_json)
             VALUES (?1, 0, ?2, ?3, ?3, ?4, ?5)",
            params![
                header.id,
                header.cwd,
                now,
                header.parent_session,
                header_json
            ],
        )?;
        if inserted == 0 {
            return Err(StoreError::AlreadyExists(header.id.clone()).into());
        }
        Ok(header.id.clone())
    }

    fn load(&self, id: &SessionId) -> Result<SessionData> {
        let conn = self.connection();
        let row = conn
            .query_row(
                "SELECT version, header_json FROM sessions WHERE id = ?1",
                params![id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((version, header_json)) = row else {
            return Err(StoreError::NotFound(id.clone()).into());
        };
        let header: SessionHeader = serde_json::from_str(&header_json)
            .with_context(|| format!("corrupt header in session {id}"))?;
        let rows = {
            let mut statement = conn.prepare(
                "SELECT id, parent_id, timestamp, data_json
                 FROM entries WHERE session_id = ?1 ORDER BY seq",
            )?;
            statement
                .query_map(params![id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut entries = Vec::with_capacity(rows.len());
        for (entry_id, parent_id, timestamp, data_json) in rows {
            let data = serde_json::from_str(&data_json)
                .with_context(|| format!("corrupt entry {entry_id} in session {id}"))?;
            entries.push(SessionEntry {
                id: entry_id,
                parent_id,
                timestamp,
                data,
            });
        }
        Ok(SessionData {
            header,
            entries,
            version: version as u64,
        })
    }

    fn append(&self, id: &SessionId, entry: &SessionEntry, expect_version: u64) -> Result<u64> {
        let mut conn = self.connection();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = read_version_and_leaf(&tx, id)?;
        let Some((version, remote_leaf)) = current else {
            return Err(StoreError::NotFound(id.clone()).into());
        };
        if version as u64 != expect_version {
            return Err(StoreError::Diverged { remote_leaf }.into());
        }
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM entries WHERE session_id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO entries (session_id, seq, id, parent_id, timestamp, kind, data_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                seq,
                entry.id,
                entry.parent_id,
                entry.timestamp,
                super::entry_kind(&entry.data),
                serde_json::to_string(&entry.data)?
            ],
        )?;
        let next = version + 1;
        // The leaf column follows every append for querying, but the stored
        // header is only rewritten by `set_leaf`: the JSONL backend treats
        // "last entry is the leaf" as implicit, and export must agree.
        let now = now_millis() as i64;
        tx.execute(
            "UPDATE sessions
                SET version = ?2, leaf_id = ?3, updated_at = ?4, owner_token = ?5,
                    entry_count = entry_count + 1, message_count = message_count + ?6
              WHERE id = ?1",
            params![
                id,
                next,
                entry.id,
                now,
                self.instance,
                if is_counted_message(&entry.data) {
                    1
                } else {
                    0
                }
            ],
        )?;
        record_event(&tx, id, &self.instance, "append", now, None)?;
        tx.commit()?;
        Ok(next as u64)
    }

    fn set_leaf(&self, id: &SessionId, leaf: Option<&str>, expect_version: u64) -> Result<u64> {
        let mut conn = self.connection();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = read_version_and_leaf(&tx, id)?;
        let Some((version, remote_leaf)) = current else {
            return Err(StoreError::NotFound(id.clone()).into());
        };
        if version as u64 != expect_version {
            return Err(StoreError::Diverged { remote_leaf }.into());
        }
        let next = version + 1;
        let header_json = next_header_json(&tx, id, leaf)?;
        tx.execute(
            "UPDATE sessions SET version = ?2, leaf_id = ?3, updated_at = ?4, header_json = ?5
              WHERE id = ?1",
            params![id, next, leaf, now_millis() as i64, header_json],
        )?;
        tx.commit()?;
        Ok(next as u64)
    }

    fn list(&self, cwd: &str) -> Result<Vec<SessionSummary>> {
        let conn = self.connection();
        let mut statement = conn.prepare(
            "SELECT id, name, message_count, updated_at
             FROM sessions WHERE cwd = ?1 ORDER BY updated_at DESC, id",
        )?;
        let rows = statement
            .query_map(params![cwd], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(id, name, messages, updated_at)| SessionSummary {
                // A database has no per-session file; the id is the handle and
                // the short form is what the picker shows.
                path: PathBuf::from(&id),
                label: id.chars().take(8).collect(),
                id,
                name,
                messages: messages as usize,
                modified_ms: updated_at as u64,
            })
            .collect())
    }

    fn last(&self, cwd: &str) -> Result<Option<SessionId>> {
        Ok(self.list(cwd)?.into_iter().next().map(|summary| summary.id))
    }

    fn find(&self, cwd: &str, reference: &str) -> Result<SessionId> {
        let conn = self.connection();
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM sessions
                  WHERE cwd = ?1 AND (id = ?2 OR id LIKE ?3)
                  ORDER BY updated_at DESC LIMIT 1",
                params![cwd, reference, format!("%{reference}%")],
                |row| row.get(0),
            )
            .optional()?;
        found.ok_or_else(|| StoreError::NotFound(reference.to_string()).into())
    }

    fn delete(&self, id: &SessionId) -> Result<()> {
        let conn = self.connection();
        let removed = conn.execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
        if removed == 0 {
            return Err(StoreError::NotFound(id.clone()).into());
        }
        Ok(())
    }

    fn location(&self, _id: &SessionId) -> Option<PathBuf> {
        None
    }

    fn instances(&self) -> Result<Vec<super::store::InstanceRow>> {
        let conn = self.connection();
        let cutoff = now_millis() as i64 - INSTANCE_TTL_MS;
        let mut statement = conn.prepare(
            "SELECT instance, MAX(created_at), COUNT(DISTINCT session_id)
             FROM events WHERE created_at >= ?1
             GROUP BY instance ORDER BY MAX(created_at) DESC",
        )?;
        let rows = statement
            .query_map(params![cutoff], |row| {
                Ok(super::store::InstanceRow {
                    instance: row.get(0)?,
                    last_seen_ms: row.get::<_, i64>(1)? as u64,
                    sessions: row.get::<_, i64>(2)? as usize,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn instance_id(&self) -> Option<String> {
        Some(self.instance.clone())
    }

    fn announce_session(&self, id: &SessionId) -> Result<()> {
        self.write_event(id, "session_announce", None)
    }

    fn release_session(&self, id: &SessionId) -> Result<()> {
        self.write_event(id, "session_release", None)
    }

    fn session_holder(&self, id: &SessionId) -> Result<Option<String>> {
        let conn = self.connection();
        let cutoff = now_millis() as i64 - INSTANCE_TTL_MS;
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT instance, kind FROM events
                  WHERE session_id = ?1
                    AND kind IN ('session_announce', 'session_release')
                    AND created_at >= ?2
                  ORDER BY seq DESC LIMIT 1",
                params![id, cutoff],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((instance, kind)) if kind == "session_announce" => Some(instance),
            _ => None,
        })
    }

    fn request_takeover(
        &self,
        id: &SessionId,
        requester: &str,
    ) -> Result<Option<super::store::TakeoverRequest>> {
        let Some(holder) = self.session_holder(id)? else {
            return Ok(None);
        };
        if holder == requester {
            return Ok(None);
        }
        let mut conn = self.connection();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // One unanswered request per requester: asking again only polls.
        let existing: Option<i64> = tx
            .query_row(
                "SELECT e.seq FROM events e
                  WHERE e.session_id = ?1 AND e.kind = 'takeover_request' AND e.instance = ?2
                    AND NOT EXISTS (
                        SELECT 1 FROM events a
                         WHERE a.kind IN ('takeover_accept', 'takeover_refuse')
                           AND a.payload = CAST(e.seq AS TEXT))
                  ORDER BY e.seq DESC LIMIT 1",
                params![id, requester],
                |row| row.get(0),
            )
            .optional()?;
        let seq = match existing {
            Some(seq) => seq,
            None => {
                record_event(
                    &tx,
                    id,
                    requester,
                    "takeover_request",
                    now_millis() as i64,
                    Some(&holder),
                )?;
                tx.last_insert_rowid()
            }
        };
        tx.commit()?;
        Ok(Some(super::store::TakeoverRequest {
            seq,
            session: id.clone(),
            requester: requester.to_string(),
            holder,
        }))
    }

    fn takeover_answer(&self, seq: i64) -> Result<Option<bool>> {
        let conn = self.connection();
        let kind: Option<String> = conn
            .query_row(
                "SELECT kind FROM events
                  WHERE payload = ?1 AND kind IN ('takeover_accept', 'takeover_refuse')
                  ORDER BY seq DESC LIMIT 1",
                params![seq.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(kind.map(|kind| kind == "takeover_accept"))
    }

    fn pending_takeover(&self, id: &SessionId) -> Result<Option<super::store::TakeoverRequest>> {
        let conn = self.connection();
        let row: Option<(i64, String)> = conn
            .query_row(
                "SELECT e.seq, e.instance FROM events e
                  WHERE e.session_id = ?1 AND e.kind = 'takeover_request'
                    AND e.payload = ?2
                    AND NOT EXISTS (
                        SELECT 1 FROM events a
                         WHERE a.kind IN ('takeover_accept', 'takeover_refuse')
                           AND a.payload = CAST(e.seq AS TEXT))
                  ORDER BY e.seq DESC LIMIT 1",
                params![id, self.instance],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(seq, requester)| super::store::TakeoverRequest {
            seq,
            session: id.clone(),
            requester,
            holder: self.instance.clone(),
        }))
    }

    fn answer_takeover(&self, request: &super::store::TakeoverRequest, accept: bool) -> Result<()> {
        let mut conn = self.connection();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now_millis() as i64;
        record_event(
            &tx,
            &request.session,
            &self.instance,
            if accept {
                "takeover_accept"
            } else {
                "takeover_refuse"
            },
            now,
            Some(&request.seq.to_string()),
        )?;
        if accept {
            record_event(
                &tx,
                &request.session,
                &self.instance,
                "session_release",
                now,
                None,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn export_jsonl(&self, id: &SessionId) -> Result<String> {
        let data = self.load(id)?;
        let mut text = serde_json::to_string(&data.header)?;
        text.push('\n');
        for entry in &data.entries {
            text.push_str(&serde_json::to_string(entry)?);
            text.push('\n');
        }
        Ok(text)
    }
}

/// Reads the compare-and-swap token and the leaf a stale writer is told about.
fn read_version_and_leaf(
    tx: &rusqlite::Transaction<'_>,
    id: &SessionId,
) -> Result<Option<(i64, Option<String>)>> {
    let row: Option<(i64, String)> = tx
        .query_row(
            "SELECT version, header_json FROM sessions WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((version, header_json)) = row else {
        return Ok(None);
    };
    let header: SessionHeader = serde_json::from_str(&header_json)
        .with_context(|| format!("corrupt header in session {id}"))?;
    // The header only carries a leaf after a checkout; otherwise the last
    // entry is the leaf, and a stale writer must be told which one to fork at.
    let leaf = match header.leaf_id {
        Some(leaf) => Some(leaf),
        None => tx
            .query_row(
                "SELECT id FROM entries WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
                params![id],
                |row| row.get(0),
            )
            .optional()?,
    };
    Ok(Some((version, leaf)))
}

/// Rewrites the stored header with a new active leaf, so the verbatim copy
/// stays in sync with the indexed column.
fn next_header_json(
    tx: &rusqlite::Transaction<'_>,
    id: &SessionId,
    leaf: Option<&str>,
) -> Result<String> {
    let current: String = tx.query_row(
        "SELECT header_json FROM sessions WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?;
    let mut header: SessionHeader = serde_json::from_str(&current)?;
    header.leaf_id = leaf.map(str::to_string);
    Ok(serde_json::to_string(&header)?)
}

/// Whether an entry counts toward the listing's message number. System
/// prompts are excluded, matching what `SessionManager::messages` returns.
fn is_counted_message(data: &super::EntryData) -> bool {
    use crate::types::Message;
    match data {
        super::EntryData::Message { message } => !matches!(message, Message::System { .. }),
        _ => false,
    }
}

/// Whether `table` already has `column`; SQLite has no
/// `ADD COLUMN IF NOT EXISTS`.
fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = statement.query_map([], |row| row.get::<_, String>(1))?;
    for name in names {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// One process's entry in `events`.
///
/// The pid keeps it readable; the timestamp separates a restart that reuses
/// the pid.
fn new_instance_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(now_millis() as u128);
    format!("{:08x}-{:04x}", std::process::id(), hasher.finish() as u16)
}

fn record_event(
    tx: &rusqlite::Transaction<'_>,
    session: &SessionId,
    instance: &str,
    kind: &str,
    at: i64,
    payload: Option<&str>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO events (session_id, instance, kind, created_at, payload) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![session, instance, kind, at, payload],
    )?;
    Ok(())
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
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

    fn temp_db(name: &str) -> (PathBuf, PathBuf) {
        let dir = crate::test_support::temp_dir(name);
        let db = dir.join("sessions.db");
        (dir, db)
    }

    #[test]
    fn create_load_and_delete_round_trip() {
        let (dir, db) = temp_db("sqlite-store-round-trip");
        let store = SqliteStore::open(&db).unwrap();
        let id = store.create(&header("abc-1", "/work")).unwrap();
        assert_eq!(
            store
                .create(&header("abc-1", "/work"))
                .unwrap_err()
                .to_string(),
            StoreError::AlreadyExists("abc-1".to_string()).to_string()
        );

        let loaded = store.load(&id).unwrap();
        assert_eq!(loaded.header.id, "abc-1");
        assert_eq!(loaded.header.timestamp, "2026-01-01T00:00:00.000Z");
        assert!(loaded.entries.is_empty());
        assert_eq!(loaded.version, 0);

        store.delete(&id).unwrap();
        let missing = store.load(&id).unwrap_err();
        assert_eq!(
            missing.downcast_ref::<StoreError>().cloned(),
            Some(StoreError::NotFound("abc-1".to_string()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_advances_the_version_and_the_leaf() {
        let (dir, db) = temp_db("sqlite-store-append");
        let store = SqliteStore::open(&db).unwrap();
        let id = store.create(&header("abc-2", "/work")).unwrap();
        let v1 = store.append(&id, &entry("e1", None), 0).unwrap();
        let v2 = store.append(&id, &entry("e2", Some("e1")), v1).unwrap();
        assert_eq!((v1, v2), (1, 2));

        let reloaded = SqliteStore::open(&db).unwrap().load(&id).unwrap();
        assert_eq!(reloaded.version, 2);
        // Appending does not rewrite the header: the leaf is the last entry,
        // exactly as in the JSONL backend.
        assert_eq!(reloaded.header.leaf_id, None);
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
    fn a_stale_writer_is_told_it_diverged() {
        let (dir, db) = temp_db("sqlite-store-diverge");
        let writer = SqliteStore::open(&db).unwrap();
        let id = writer.create(&header("abc-3", "/work")).unwrap();
        let stale_version = writer.load(&id).unwrap().version;
        writer
            .append(&id, &entry("e1", None), stale_version)
            .unwrap();

        let error = writer
            .append(&id, &entry("e2", Some("e1")), stale_version)
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<StoreError>(),
            Some(StoreError::Diverged { remote_leaf: Some(leaf) }) if leaf == "e1"
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_leaf_clears_and_records_the_marker() {
        let (dir, db) = temp_db("sqlite-store-leaf");
        let store = SqliteStore::open(&db).unwrap();
        let id = store.create(&header("abc-4", "/work")).unwrap();
        let v1 = store.append(&id, &entry("e1", None), 0).unwrap();
        let v2 = store.set_leaf(&id, Some("e1"), v1).unwrap();
        let reloaded = store.load(&id).unwrap();
        assert_eq!(reloaded.version, v2);
        assert_eq!(reloaded.header.leaf_id.as_deref(), Some("e1"));

        let v3 = store.set_leaf(&id, None, v2).unwrap();
        let cleared = store.load(&id).unwrap();
        assert_eq!(cleared.version, v3);
        assert_eq!(cleared.header.leaf_id, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_find_and_last_filter_by_cwd() {
        let (dir, db) = temp_db("sqlite-store-list");
        let store = SqliteStore::open(&db).unwrap();
        let mine = store.create(&header("abc-5", "/work")).unwrap();
        store.create(&header("abc-6", "/other")).unwrap();
        store.append(&mine, &entry("e1", None), 0).unwrap();

        let listed = store.list("/work").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "abc-5");
        assert_eq!(listed[0].messages, 0, "labels are not messages");
        assert_eq!(store.last("/work").unwrap(), Some("abc-5".to_string()));
        assert_eq!(store.find("/work", "abc").unwrap(), "abc-5");
        assert!(store.find("/work", "nope").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_matches_the_jsonl_backend_byte_for_byte() {
        let (dir, db) = temp_db("sqlite-store-export");
        let sqlite = SqliteStore::open(&db).unwrap();
        let jsonl = crate::session::JsonlStore::new(dir.join("jsonl"));

        let header = header("abc-7", "/work");
        let sid = sqlite.create(&header).unwrap();
        let jid = jsonl.create(&header).unwrap();
        for (index, id) in ["e1", "e2"].iter().enumerate() {
            let parent = (index > 0).then_some("e1");
            sqlite
                .append(&sid, &entry(id, parent), index as u64)
                .unwrap();
            jsonl.append(&jid, &entry(id, parent), 0).unwrap();
        }
        assert_eq!(
            sqlite.export_jsonl(&sid).unwrap(),
            jsonl.export_jsonl(&jid).unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Several connections to one file, each retrying on `Diverged`, is what
    /// two wind-pi instances on the same project look like.
    #[test]
    fn concurrent_writers_converge_without_losing_entries() {
        let (dir, db) = temp_db("sqlite-store-concurrent");
        let setup = SqliteStore::open(&db).unwrap();
        let id = setup.create(&header("abc-8", "/work")).unwrap();
        drop(setup);

        let mut handles = Vec::new();
        for worker in 0..4 {
            let db = db.clone();
            let id = id.clone();
            handles.push(std::thread::spawn(move || {
                let store = SqliteStore::open(&db).unwrap();
                for index in 0..25 {
                    let entry = entry(&format!("w{worker}-{index}"), None);
                    loop {
                        let version = store
                            .load(&id)
                            .unwrap_or_else(|error| panic!("load failed: {error:#}"))
                            .version;
                        match store.append(&id, &entry, version) {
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
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let loaded = SqliteStore::open(&db).unwrap().load(&id).unwrap();
        assert_eq!(loaded.entries.len(), 100);
        assert_eq!(loaded.version, 100);
        let unique: std::collections::HashSet<&str> = loaded
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(unique.len(), 100);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forward_slash_path() {
        let dir = crate::test_support::temp_dir("sqlite-fwdslash");
        let forward = format!("{}/sessions.db", dir.to_string_lossy().replace('\\', "/"));
        SqliteStore::open(&forward).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `/session instances` is only meaningful when several processes share one database.
#[cfg(test)]
mod instance_tests {
    use super::*;

    fn header(id: &str) -> SessionHeader {
        SessionHeader {
            kind: "session".to_string(),
            version: super::super::SESSION_VERSION,
            id: id.to_string(),
            timestamp: "2026-01-01T00:00:00.000Z".to_string(),
            cwd: "/work".to_string(),
            parent_session: None,
            leaf_id: None,
        }
    }

    fn entry(id: &str) -> SessionEntry {
        SessionEntry {
            id: id.to_string(),
            parent_id: None,
            timestamp: "2026-01-01T00:00:01.000Z".to_string(),
            data: super::super::EntryData::Label {
                label: format!("label {id}"),
            },
        }
    }

    #[test]
    fn two_connections_see_each_other() {
        let dir = crate::test_support::temp_dir("sqlite-instances");
        let db = dir.join("sessions.db");
        let first = SqliteStore::open(&db).unwrap();
        let second = SqliteStore::open(&db).unwrap();
        let id = first.create(&header("abc-1")).unwrap();
        second.append(&id, &entry("e1"), 0).unwrap();
        first.append(&id, &entry("e2"), 1).unwrap();

        let seen = first.instances().unwrap();
        assert_eq!(seen.len(), 2, "both writers are visible: {seen:?}");
        assert!(seen.iter().all(|row| row.sessions == 1));
        assert!(seen.iter().any(|row| row.instance == first.instance));
        assert!(seen.iter().any(|row| row.instance == second.instance));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_takeover_request_reaches_the_holder_and_releases_the_session() {
        let dir = crate::test_support::temp_dir("sqlite-takeover");
        let db = dir.join("sessions.db");
        let holder = SqliteStore::open(&db).unwrap();
        let other = SqliteStore::open(&db).unwrap();
        let id = holder.create(&header("abc-3")).unwrap();
        let holder_id = holder.instance.clone();
        let other_id = other.instance.clone();

        holder.announce_session(&id).unwrap();
        assert_eq!(
            other.session_holder(&id).unwrap().as_deref(),
            Some(holder_id.as_str())
        );
        // The holder asking itself is not a takeover.
        assert_eq!(holder.request_takeover(&id, &holder_id).unwrap(), None);

        let request = other
            .request_takeover(&id, &other_id)
            .unwrap()
            .expect("request");
        assert_eq!(request.holder, holder_id);
        assert_eq!(other.takeover_answer(request.seq).unwrap(), None);
        // Asking again only polls the same row.
        let again = other
            .request_takeover(&id, &other_id)
            .unwrap()
            .expect("same request");
        assert_eq!(again.seq, request.seq);

        let pending = holder.pending_takeover(&id).unwrap().expect("pending");
        assert_eq!(pending.seq, request.seq);
        assert_eq!(pending.requester, other_id);
        holder.answer_takeover(&pending, true).unwrap();

        assert_eq!(other.takeover_answer(request.seq).unwrap(), Some(true));
        assert_eq!(
            other.session_holder(&id).unwrap(),
            None,
            "accepting withdraws the announcement"
        );
        assert_eq!(holder.pending_takeover(&id).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_takeover_leaves_the_holder_in_place() {
        let dir = crate::test_support::temp_dir("sqlite-takeover-refused");
        let db = dir.join("sessions.db");
        let holder = SqliteStore::open(&db).unwrap();
        let other = SqliteStore::open(&db).unwrap();
        let id = holder.create(&header("abc-4")).unwrap();
        holder.announce_session(&id).unwrap();

        let request = other
            .request_takeover(&id, &other.instance)
            .unwrap()
            .expect("request");
        let pending = holder.pending_takeover(&id).unwrap().expect("pending");
        holder.answer_takeover(&pending, false).unwrap();

        assert_eq!(other.takeover_answer(request.seq).unwrap(), Some(false));
        assert_eq!(
            other.session_holder(&id).unwrap().as_deref(),
            Some(holder.instance.as_str())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_jsonl_backend_sees_no_instances() {
        let dir = crate::test_support::temp_dir("jsonl-instances");
        let store = super::super::JsonlStore::new(&dir);
        assert!(store.instances().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_database_gains_the_owner_column() {
        let dir = crate::test_support::temp_dir("sqlite-migrate");
        let db = dir.join("sessions.db");
        {
            // A v1 database: the schema before `owner_token` and `events`.
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version (version) VALUES (1);
                 CREATE TABLE sessions (
                    id TEXT PRIMARY KEY, version INTEGER NOT NULL DEFAULT 0,
                    cwd TEXT NOT NULL, created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL, name TEXT, parent_id TEXT,
                    leaf_id TEXT, header_json TEXT NOT NULL,
                    entry_count INTEGER NOT NULL DEFAULT 0,
                    message_count INTEGER NOT NULL DEFAULT 0);",
            )
            .unwrap();
        }
        let store = SqliteStore::open(&db).unwrap();
        let id = store.create(&header("abc-2")).unwrap();
        store.append(&id, &entry("e1"), 0).unwrap();
        assert_eq!(store.instances().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
