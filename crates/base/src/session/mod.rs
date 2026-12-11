//! Session domain: the stored shapes every backend shares.
//!
//! The shapes stay here, below the backends and the manager, so a new store
//! implements the same entries without depending on the root crate.

pub mod jsonl;
pub mod sqlite;
pub mod format;
pub mod manager;
pub mod store;

pub use format::*;
pub use store::{SessionData, SessionId, SessionStore, StoreError};
pub use manager::*;
pub use jsonl::JsonlStore;
pub use sqlite::SqliteStore;

/// Current session format version.
pub const SESSION_VERSION: u32 = 4;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::plan::{
    BlockedPayload, GoalOutcome, NodeStatus, ObjectiveAnalysis, Plan, PlanVerdict,
};
use crate::types::Message;

/// First line of a session file; metadata only, not part of the entry tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHeader {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    pub id: String,
    pub timestamp: String,
    pub cwd: String,
    #[serde(rename = "parentSession", skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
    /// Active leaf after a `/tree` checkout. Cleared by the next append, which
    /// makes the last entry the leaf again. A reader that does not know the
    /// field ignores it.
    #[serde(rename = "leafId", skip_serializing_if = "Option::is_none")]
    pub leaf_id: Option<String>,
}

/// One node in the session tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEntry {
    pub id: String,
    #[serde(rename = "parentId")]
    pub parent_id: Option<String>,
    pub timestamp: String,
    #[serde(flatten)]
    pub data: EntryData,
}

/// The payload of a session entry; the serde tag is the entry `type`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EntryData {
    Message {
        message: Message,
    },
    ModelChange {
        provider: String,
        #[serde(rename = "modelId")]
        model_id: String,
    },
    ThinkingLevelChange {
        #[serde(rename = "thinkingLevel")]
        thinking_level: String,
    },
    Compaction {
        summary: String,
        #[serde(rename = "firstKeptEntryId")]
        first_kept_entry_id: String,
        #[serde(rename = "tokensBefore")]
        tokens_before: u64,
    },
    BranchSummary {
        summary: String,
    },
    Label {
        label: String,
    },
    SessionInfo {
        name: String,
    },
    /// The plan this session is following, as a snapshot.
    PlanCreated {
        plan: Plan,
    },
    /// One node changed state; the plan is the previous snapshot plus these.
    PlanNodeChanged {
        node: String,
        status: NodeStatus,
        attempt: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked: Option<BlockedPayload>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verdict: Option<crate::plan::VerifyEvidence>,
    },
    /// A replanned snapshot, replacing everything before it.
    PlanReplaced {
        plan: Plan,
        reason: String,
    },
    /// Structured goal analysis produced before decomposition.
    PlanAnalysis {
        analysis: ObjectiveAnalysis,
    },
    /// Quantified summary of a finished plan run.
    PlanVerdict {
        verdict: PlanVerdict,
    },
    /// Why the goal run stopped; `Achieved` means every required criterion passed.
    PlanGoalOutcome {
        outcome: GoalOutcome,
    },
}

/// One row in a session listing.
#[derive(Debug, Clone)]
pub struct SessionSummary {
    /// Backend handle: a file path for the JSONL backend, the id for SQLite.
    pub path: PathBuf,
    /// What the picker shows: a readable handle, not a UUID.
    pub label: String,
    pub id: String,
    pub name: Option<String>,
    pub messages: usize,
    pub modified_ms: u64,
}
