//! The storage port every session backend implements.
//!
//! The domain (`Session`, entry tree, branch rebuilding) knows nothing about
//! files or rows: everything that persists goes through [`SessionStore`]. A
//! backend decides how concurrency is handled — the JSONL backend serialises
//! inside one process and cannot detect another writer, a database backend
//! compares [`SessionData::version`] and reports [`StoreError::Diverged`].

use std::path::PathBuf;

use anyhow::Result;

use super::{SessionEntry, SessionHeader, SessionSummary};

/// Stable session identifier: the same value the header carries.
pub type SessionId = String;

/// One session as a backend returns it.
#[derive(Debug, Clone)]
pub struct SessionData {
    pub header: SessionHeader,
    pub entries: Vec<SessionEntry>,
    /// Optimistic-concurrency token.
    ///
    /// A backend that cannot compare writers (JSONL) always reports 0 and
    /// ignores it on write; a backend that can (SQLite) returns a value that
    /// changes on every successful write, so a stale writer gets
    /// [`StoreError::Diverged`] instead of silently overwriting the leaf.
    pub version: u64,
}

/// One process that recently wrote through this store.
///
/// Only a shared backend can see other instances; the file backend has no
/// place to record them and returns an empty list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceRow {
    pub instance: String,
    pub last_seen_ms: u64,
    pub sessions: usize,
}

/// Why a store operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    NotFound(String),
    AlreadyExists(String),
    /// The backend could not get its lock inside the deadline.
    Busy,
    /// Another writer changed the session since this one loaded it.
    Diverged { remote_leaf: Option<String> },
    /// The stored data does not parse; the caller must not retry blindly.
    Corrupt(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(id) => write!(formatter, "session not found: {id}"),
            Self::AlreadyExists(id) => write!(formatter, "session already exists: {id}"),
            Self::Busy => write!(formatter, "the session store is busy"),
            Self::Diverged { remote_leaf } => match remote_leaf {
                Some(leaf) => write!(
                    formatter,
                    "another instance changed this session (leaf {leaf})"
                ),
                None => write!(formatter, "another instance changed this session"),
            },
            Self::Corrupt(reason) => write!(formatter, "corrupt session data: {reason}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Persistence for sessions. Implementations must be usable from several
/// threads at once.
pub trait SessionStore: Send + Sync {
    /// Creates a new session. Must never overwrite an existing one.
    fn create(&self, header: &SessionHeader) -> Result<SessionId>;

    fn load(&self, id: &SessionId) -> Result<SessionData>;

    /// Appends one entry and returns the new version.
    fn append(&self, id: &SessionId, entry: &SessionEntry, expect_version: u64) -> Result<u64>;

    /// Records the active leaf. `None` clears a checkout marker.
    fn set_leaf(&self, id: &SessionId, leaf: Option<&str>, expect_version: u64) -> Result<u64>;

    /// Sessions belonging to `cwd`, most recently modified first.
    fn list(&self, cwd: &str) -> Result<Vec<SessionSummary>>;

    /// The most recently modified session for `cwd`.
    fn last(&self, cwd: &str) -> Result<Option<SessionId>>;

    /// Resolves an id prefix (or, for file backends, a path) to a session id.
    fn find(&self, cwd: &str, reference: &str) -> Result<SessionId>;

    fn delete(&self, id: &SessionId) -> Result<()>;

    /// The backend-specific location, for display and export. Databases have
    /// no per-session path and return `None`.
    fn location(&self, id: &SessionId) -> Option<PathBuf>;

    /// The session rendered as JSONL, so export works on every backend.
    fn export_jsonl(&self, id: &SessionId) -> Result<String>;

    /// Other processes that wrote through this store recently.
    ///
    /// The JSONL backend has no shared state to read and returns nothing.
    fn instances(&self) -> Result<Vec<InstanceRow>> {
        Ok(Vec::new())
    }
}
