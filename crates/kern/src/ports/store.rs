//! `store` port: the session backend behind `Session`.
//!
//! Entries stay JSONL lines so an export is still byte-for-byte the stored
//! file; `expect_version` carries the CAS the live store already enforces.

pub trait StorePort: Send + Sync {
    fn create(&self, header: &SessionHeader) -> Result<String, StoreError>;
    fn load(&self, id: &str) -> Result<SessionData, StoreError>;
    fn append(&self, id: &str, entry: &str, expect_version: u64) -> Result<u64, StoreError>;
    fn set_leaf(
        &self,
        id: &str,
        leaf: Option<&str>,
        expect_version: u64,
    ) -> Result<u64, StoreError>;
    fn list(&self, cwd: &str) -> Result<Vec<SessionSummary>, StoreError>;
    fn delete(&self, id: &str) -> Result<(), StoreError>;
    fn instances(&self) -> Vec<InstanceRow>;
}

/// Mirrors the header a backend stores; `leaf` lives on the data because it
/// changes with every checkout while the header does not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionHeader {
    pub kind: String,
    pub version: u32,
    pub id: String,
    pub timestamp: String,
    pub cwd: String,
    pub parent_session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionData {
    pub header: SessionHeader,
    pub entries: Vec<String>,
    pub leaf: Option<String>,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub label: String,
    pub name: Option<String>,
    pub messages: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceRow {
    pub session_id: String,
    pub owner: String,
    pub heartbeat: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    NotFound,
    VersionConflict,
    Io,
}
