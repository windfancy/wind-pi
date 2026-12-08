//! Persistent sessions: an entry tree with a pluggable store.
//!
//! The domain here — entries, branched transcripts, exports — knows nothing
//! about files or rows. Everything that persists goes through
//! [`SessionStore`]; [`JsonlStore`] is the file backend and the default.

pub mod import;
pub mod jsonl;
pub mod sqlite;
pub mod store;

pub use jsonl::JsonlStore;
pub use sqlite::SqliteStore;
pub use store::{SessionData, SessionId, SessionStore, StoreError};

use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::ai::types::{Message, now_millis};

/// Current session format version.
pub const SESSION_VERSION: u32 = 4;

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
        plan: crate::agent::plan::Plan,
    },
    /// One node changed state; the plan is the previous snapshot plus these.
    PlanNodeChanged {
        node: String,
        status: crate::agent::plan::NodeStatus,
        attempt: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked: Option<crate::agent::plan::BlockedPayload>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<String>,
    },
    /// A replanned snapshot, replacing everything before it.
    PlanReplaced {
        plan: crate::agent::plan::Plan,
        reason: String,
    },
}

/// One row of the session tree, in display order.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeRow {
    pub id: String,
    pub depth: usize,
    pub kind: &'static str,
    pub summary: String,
    pub on_branch: bool,
}

/// The entry type shown in the tree.
fn entry_kind(data: &EntryData) -> &'static str {
    match data {
        EntryData::Message { message } => match message {
            Message::User { .. } => "user",
            Message::Assistant(_) => "assistant",
            Message::ToolResult { .. } => "tool",
            Message::System { .. } => "system",
        },
        EntryData::ModelChange { .. } => "model",
        EntryData::ThinkingLevelChange { .. } => "thinking",
        EntryData::Compaction { .. } => "compaction",
        EntryData::BranchSummary { .. } => "branch",
        EntryData::Label { .. } => "label",
        EntryData::SessionInfo { .. } => "session",
        EntryData::PlanCreated { .. } | EntryData::PlanNodeChanged { .. } => "plan",
        EntryData::PlanReplaced { .. } => "plan",
    }
}

/// A one-line summary of an entry for the tree.
fn entry_summary(data: &EntryData) -> String {
    let shorten = |text: &str| {
        let line = text.lines().next().unwrap_or_default().trim();
        if line.chars().count() <= 60 {
            line.to_string()
        } else {
            format!("{}...", line.chars().take(60).collect::<String>())
        }
    };
    match data {
        EntryData::Message { message } => match message {
            Message::User { content, .. } => shorten(content),
            Message::Assistant(assistant) => shorten(&assistant.text()),
            Message::ToolResult { content, .. } => shorten(content),
            Message::System { .. } => "(system prompt)".to_string(),
        },
        EntryData::ModelChange { model_id, .. } => model_id.clone(),
        EntryData::ThinkingLevelChange { thinking_level } => thinking_level.clone(),
        EntryData::Compaction { tokens_before, .. } => format!("before {tokens_before} tokens"),
        EntryData::BranchSummary { .. } => "branch summary".to_string(),
        EntryData::Label { label } => label.clone(),
        EntryData::SessionInfo { name } => name.clone(),
        EntryData::PlanCreated { plan } => {
            format!("{} ({} steps)", plan.objective, plan.nodes.len())
        }
        EntryData::PlanNodeChanged { node, status, .. } => {
            format!("{node}: {}", status.as_str())
        }
        EntryData::PlanReplaced { plan, reason } => {
            format!("replanned ({}): {}", reason, plan.objective)
        }
    }
}

/// A session held in memory, with its active branch and its store.
///
/// `path` is the backend location, for display and export. A database backend
/// has no per-session path, so callers that only need identity use
/// [`SessionManager::id`].
pub struct SessionManager {
    store: Arc<dyn SessionStore>,
    id: SessionId,
    data: SessionData,
    leaf: Option<String>,
    path: PathBuf,
    /// Set when a write had to continue in a new session because another
    /// instance moved the leaf. Taken by the front end, which shows it.
    fork_notice: Option<ForkNotice>,
}

/// Why a write landed in a different session than the one that was open.
///
/// Emitted when the store reports [`StoreError::Diverged`]: another instance
/// appended to the session after this one loaded it, so continuing here would
/// silently overwrite that instance's branch. The write is retried on a fork
/// of the other instance's leaf instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkNotice {
    pub from: SessionId,
    pub to: SessionId,
    pub remote_leaf: Option<String>,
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

impl SessionManager {
    /// The default session directory: `<cwd>/sessions`.
    ///
    /// Sessions are run output, so they live under the working directory instead
    /// of the config directory; `--session-dir` / the `session-dir` setting still
    /// overrides the location.
    pub fn default_sessions_dir(cwd: &Path) -> PathBuf {
        cwd.join("sessions")
    }

    /// Creates a new session file under `sessions_dir` for `cwd`.
    ///
    /// Every project shares one flat directory, so the session name has to carry
    /// the whole story: `2026-01-01_09-30-15_1a2b3c4d.jsonl`.
    pub fn create(cwd: &Path, sessions_dir: &Path, parent: Option<&Path>) -> Result<Self> {
        let store: Arc<dyn SessionStore> = Arc::new(JsonlStore::new(sessions_dir));
        Self::create_with(store, cwd, parent)
    }

    /// Creates a session in an explicitly chosen backend.
    pub fn create_with(
        store: Arc<dyn SessionStore>,
        cwd: &Path,
        parent: Option<&Path>,
    ) -> Result<Self> {
        let id = session_id();
        let header = SessionHeader {
            kind: "session".to_string(),
            version: SESSION_VERSION,
            id: id.clone(),
            timestamp: ms_to_iso(now_millis()),
            cwd: cwd.to_string_lossy().into_owned(),
            parent_session: parent.map(|path| path.to_string_lossy().into_owned()),
            leaf_id: None,
        };
        let id = store.create(&header)?;
        let path = store.location(&id).unwrap_or_default();
        Ok(Self {
            store,
            id,
            data: SessionData {
                header,
                entries: Vec::new(),
                version: 0,
            },
            leaf: None,
            fork_notice: None,
            path,
        })
    }

    /// Loads an existing session file.
    pub fn open(path: &Path) -> Result<Self> {
        let header = read_header(path)
            .with_context(|| format!("could not read the header of {}", path.display()))?;
        let sessions_dir = path.parent().unwrap_or(Path::new("."));
        let store: Arc<dyn SessionStore> = Arc::new(JsonlStore::new(sessions_dir));
        Self::open_with(store, &header.id)
    }

    /// Loads a session from an explicitly chosen backend.
    pub fn open_with(store: Arc<dyn SessionStore>, id: &str) -> Result<Self> {
        let id = id.to_string();
        let data = store.load(&id)?;
        let leaf = data
            .header
            .leaf_id
            .clone()
            .filter(|leaf| data.entries.iter().any(|entry| entry.id == *leaf))
            .or_else(|| data.entries.last().map(|entry| entry.id.clone()));
        let path = store.location(&id).unwrap_or_default();
        Ok(Self {
            store,
            id,
            data,
            leaf,
            path,
            fork_notice: None,
        })
    }

    /// Appends an entry to the active branch.
    pub fn append(&mut self, data: EntryData) -> Result<()> {
        let entry = SessionEntry {
            id: short_id(),
            parent_id: self.leaf.clone(),
            timestamp: ms_to_iso(now_millis()),
            data,
        };
        self.write_entry(entry)
    }

    /// Appends a prepared entry; used by `append` and `fork`.
    fn write_entry(&mut self, entry: SessionEntry) -> Result<()> {
        match self.store.append(&self.id, &entry, self.data.version) {
            Ok(version) => {
                self.data.version = version;
                self.record(entry);
                self.clear_stale_leaf()
            }
            Err(error) => match divergence(&error) {
                Some(remote_leaf) => self.continue_on_a_fork(entry, remote_leaf),
                None => Err(error),
            },
        }
    }

    /// Records an entry that the store has already accepted.
    fn record(&mut self, entry: SessionEntry) {
        self.leaf = Some(entry.id.clone());
        self.data.entries.push(entry);
    }

    /// A recorded checkout leaf is only needed until the next append; after
    /// that the last entry is the leaf again, so drop it before it goes stale.
    fn clear_stale_leaf(&mut self) -> Result<()> {
        if self.data.header.leaf_id.is_some() {
            self.data.header.leaf_id = None;
            self.sync_header()?;
        }
        Ok(())
    }

    /// Retries a diverged write in a fork of the other instance's branch.
    fn continue_on_a_fork(
        &mut self,
        entry: SessionEntry,
        remote_leaf: Option<String>,
    ) -> Result<()> {
        let from = self.id.clone();
        let cwd = PathBuf::from(&self.data.header.cwd);
        let latest = Self::open_with(self.store.clone(), &from)?;
        let mut forked = match remote_leaf.as_deref() {
            Some(leaf) if latest.data.entries.iter().any(|known| known.id == leaf) => {
                latest.fork_at_to(self.store.clone(), &cwd, leaf)?
            }
            _ => latest.fork_to(self.store.clone(), &cwd)?,
        };
        let to = forked.id.clone();
        // The entry was built against this session's leaf, which no longer
        // exists on the branch the write is continuing from.
        let mut entry = entry;
        entry.parent_id = forked.leaf.clone();
        // Write into the fork directly instead of recursing: a second
        // divergence here would mean the fork was stolen within milliseconds,
        // and failing loudly beats an unbounded retry loop.
        let version = forked.store.append(&to, &entry, forked.data.version)?;
        forked.data.version = version;
        forked.record(entry);
        forked.fork_notice = Some(ForkNotice {
            from,
            to,
            remote_leaf,
        });
        *self = forked;
        Ok(())
    }

    /// Takes the pending fork notice, if a write had to move to a new session.
    pub fn take_fork_notice(&mut self) -> Option<ForkNotice> {
        self.fork_notice.take()
    }

    /// Announces this instance as the session's holder, so another instance
    /// asks before taking it over. A no-op on the JSONL backend.
    pub fn announce(&self) -> Result<()> {
        self.store.announce_session(&self.id)
    }

    /// Withdraws the announcement; called when the session is closed.
    pub fn release(&self) -> Result<()> {
        self.store.release_session(&self.id)
    }

    /// The instance holding this session, when another one announced it.
    pub fn holder(&self) -> Result<Option<String>> {
        self.store.session_holder(&self.id)
    }

    /// Asks the holder to release the session.
    pub fn request_takeover(
        &self,
        requester: &str,
    ) -> Result<Option<crate::session::store::TakeoverRequest>> {
        self.store.request_takeover(&self.id, requester)
    }

    /// Whether the holder accepted or refused a request, once it answered.
    pub fn takeover_answer(&self, seq: i64) -> Result<Option<bool>> {
        self.store.takeover_answer(seq)
    }

    /// The oldest unanswered takeover request for this instance.
    pub fn pending_takeover(&self) -> Result<Option<crate::session::store::TakeoverRequest>> {
        self.store.pending_takeover(&self.id)
    }

    /// Answers a request; accepting also withdraws the announcement.
    pub fn answer_takeover(
        &self,
        request: &crate::session::store::TakeoverRequest,
        accept: bool,
    ) -> Result<()> {
        self.store.answer_takeover(request, accept)
    }

    /// Persists the active leaf through the store.
    fn sync_header(&mut self) -> Result<()> {
        let version = self
            .store
            .set_leaf(&self.id, self.data.header.leaf_id.as_deref(), self.data.version)?;
        self.data.version = version;
        Ok(())
    }

    /// Copies a session's tree into a new session for `cwd` (used by `/fork`).
    pub fn fork(source: &Path, cwd: &Path, sessions_dir: &Path) -> Result<Self> {
        let source_session = Self::open(source)?;
        let mut session = Self::create(cwd, sessions_dir, Some(source))?;
        for entry in &source_session.data.entries {
            session.write_entry(entry.clone())?;
        }
        session.leaf = source_session.leaf.clone();
        session.data.header.leaf_id = source_session.leaf.clone();
        session.sync_header()?;
        Ok(session)
    }

    /// Copies this session's tree into a new session on `store`.
    ///
    /// The path-based [`SessionManager::fork`] cannot serve a backend without
    /// per-session files, so callers that hold a store use this instead.
    pub fn fork_to(&self, store: Arc<dyn SessionStore>, cwd: &Path) -> Result<Self> {
        let parent = PathBuf::from(&self.id);
        let mut session = Self::create_with(store, cwd, Some(parent.as_path()))?;
        for entry in &self.data.entries {
            session.write_entry(entry.clone())?;
        }
        session.leaf = self.leaf.clone();
        session.data.header.leaf_id = self.leaf.clone();
        session.sync_header()?;
        Ok(session)
    }

    /// Copies the active branch up to `entry_id` into a new session on `store`.
    pub fn fork_at_to(
        &self,
        store: Arc<dyn SessionStore>,
        cwd: &Path,
        entry_id: &str,
    ) -> Result<Self> {
        let branch = self.branch();
        let Some(position) = branch.iter().position(|entry| entry.id == entry_id) else {
            bail!("session entry not found: {entry_id}");
        };
        let parent = PathBuf::from(&self.id);
        let mut session = Self::create_with(store, cwd, Some(parent.as_path()))?;
        for entry in &branch[..=position] {
            session.write_entry((*entry).clone())?;
        }
        session.leaf = Some(entry_id.to_string());
        session.sync_header()?;
        Ok(session)
    }

    /// Copies the active branch up to `entry_id` into a new session.
    pub fn fork_at(
        source: &Path,
        cwd: &Path,
        sessions_dir: &Path,
        entry_id: &str,
    ) -> Result<Self> {
        let source_session = Self::open(source)?;
        let branch = source_session.branch();
        let Some(position) = branch.iter().position(|entry| entry.id == entry_id) else {
            bail!("session entry not found: {entry_id}");
        };
        let mut session = Self::create(cwd, sessions_dir, Some(source))?;
        for entry in &branch[..=position] {
            session.write_entry((*entry).clone())?;
        }
        session.leaf = Some(entry_id.to_string());
        Ok(session)
    }

    /// Resolves a session reference: a file path or a session ID prefix.
    pub fn find(sessions_dir: &Path, cwd: &Path, reference: &str) -> Result<PathBuf> {
        let direct = Path::new(reference);
        if direct.is_file() {
            return Ok(direct.to_path_buf());
        }
        let store = JsonlStore::new(sessions_dir);
        let id = store.find(&cwd.to_string_lossy(), reference)?;
        store
            .location(&id)
            .ok_or_else(|| anyhow::anyhow!("session not found: {reference}"))
    }

    /// Records a message on the active branch.
    pub fn append_message(&mut self, message: Message) -> Result<()> {
        self.append(EntryData::Message { message })
    }

    /// Every entry on the active branch, root first.
    pub fn branch(&self) -> Vec<&SessionEntry> {
        branch_of(&self.data.entries, self.leaf.as_deref())
    }

    /// Conversation messages on the active branch; system entries are skipped.
    pub fn messages(&self) -> Vec<Message> {
        messages_of(&self.branch())
    }

    /// Records a summary of the branch being left during tree navigation.
    pub fn apply_branch_summary(&mut self, summary: &str) -> Result<()> {
        self.append(EntryData::BranchSummary {
            summary: summary.to_string(),
        })
    }

    /// Messages after `target_id` on the active branch (the part being left).
    pub fn abandoned_messages(&self, target_id: &str) -> Vec<Message> {
        let branch = self.branch();
        let Some(position) = branch.iter().position(|entry| entry.id == target_id) else {
            return Vec::new();
        };
        branch[position + 1..]
            .iter()
            .filter_map(|entry| match &entry.data {
                EntryData::Message { message }
                    if !matches!(message, Message::System { .. }) => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    /// Records a compaction and returns the rebuilt transcript (summary plus
    /// the most recent messages).
    pub fn apply_compaction(
        &mut self,
        summary: &str,
        keep_recent_tokens: u64,
        tokens_before: usize,
    ) -> Result<Vec<Message>> {
        let entries: Vec<(&str, &Message)> = self
            .branch()
            .into_iter()
            .filter_map(|entry| match &entry.data {
                EntryData::Message { message } if !matches!(message, Message::System { .. }) => {
                    Some((entry.id.as_str(), message))
                }
                _ => None,
            })
            .collect();

        let mut start = entries.len().saturating_sub(1);
        let mut tokens = 0u64;
        for (index, (_, message)) in entries.iter().enumerate().rev() {
            tokens += crate::compaction::estimate_message_tokens(message);
            start = index;
            if tokens >= keep_recent_tokens {
                break;
            }
        }
        // The budget picks a candidate; the transcript format decides whether
        // the cut may actually fall there. See `compaction::align_cut`.
        let refs: Vec<&Message> = entries.iter().map(|(_, message)| *message).collect();
        let aligned = crate::compaction::align_cut(&refs, start);
        let first_kept = entries
            .get(aligned)
            .map(|(id, _)| (*id).to_string())
            .unwrap_or_default();

        self.append(EntryData::Compaction {
            summary: summary.to_string(),
            first_kept_entry_id: first_kept,
            tokens_before: tokens_before as u64,
        })?;
        Ok(self.messages())
    }

    /// The plan as recorded by the entries, rebuilt by replay.
    ///
    /// The entries are the authority: a side file would be a second source of
    /// truth that can disagree with the transcript after a crash.
    pub fn plan(&self) -> Option<crate::agent::plan::Plan> {
        let mut plan: Option<crate::agent::plan::Plan> = None;
        for entry in &self.data.entries {
            match &entry.data {
                EntryData::PlanCreated { plan: created } => plan = Some(created.clone()),
                EntryData::PlanReplaced {
                    plan: replaced, ..
                } => plan = Some(replaced.clone()),
                EntryData::PlanNodeChanged {
                    node,
                    status,
                    attempt,
                    blocked,
                    result,
                } => {
                    if let Some(current) = plan.as_mut()
                        && let Some(target) = current.node_mut(node)
                    {
                        target.status = *status;
                        target.attempt = *attempt;
                        target.blocked = blocked.clone();
                        target.result = result.clone();
                        current.settle();
                    }
                }
                _ => {}
            }
        }
        if let Some(plan) = plan.as_mut() {
            // A crash leaves `Running` behind; the step has to be redone.
            plan.demote_running();
            plan.settle();
        }
        plan
    }

    /// Records a new plan.
    pub fn start_plan(&mut self, plan: &crate::agent::plan::Plan) -> Result<()> {
        self.append(EntryData::PlanCreated { plan: plan.clone() })
    }

    /// Records one node after it changed state.
    pub fn record_plan_node(&mut self, node: &crate::agent::plan::PlanNode) -> Result<()> {
        self.append(EntryData::PlanNodeChanged {
            node: node.id.clone(),
            status: node.status,
            attempt: node.attempt,
            blocked: node.blocked.clone(),
            result: node.result.clone(),
        })
    }

    /// Records a replacement plan; earlier entries stay for the tree view.
    pub fn replace_plan(
        &mut self,
        plan: &crate::agent::plan::Plan,
        reason: &str,
    ) -> Result<()> {
        self.append(EntryData::PlanReplaced {
            plan: plan.clone(),
            reason: reason.to_string(),
        })
    }

    /// The latest non-empty system prompt recorded on the active branch.
    pub fn system_prompt(&self) -> Option<String> {
        self.branch().into_iter().rev().find_map(|entry| {
            let EntryData::Message {
                message: Message::System { content, .. },
            } = &entry.data
            else {
                return None;
            };
            if content.trim().is_empty() {
                None
            } else {
                Some(content.clone())
            }
        })
    }

    /// The current session name, if any.
    pub fn name(&self) -> Option<String> {
        self.branch().into_iter().rev().find_map(|entry| {
            let EntryData::SessionInfo { name } = &entry.data else {
                return None;
            };
            Some(name.clone())
        })
    }

    /// Sets a display name by appending a `session_info` entry.
    pub fn set_name(&mut self, name: &str) -> Result<()> {
        self.append(EntryData::SessionInfo {
            name: name.to_string(),
        })
    }

    /// The session identity, independent of the backend.
    pub fn id(&self) -> &SessionId {
        &self.id
    }

    /// The backend location, for display; empty for a database backend.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Deletes the session through its store.
    pub fn delete(&self) -> Result<()> {
        self.store.delete(&self.id)
    }

    /// Exports the session as JSONL, or as a small HTML page when the
    /// destination ends in `.html`.
    pub fn export_to(&self, destination: &Path) -> Result<()> {
        let html = destination
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("html"));
        if html {
            std::fs::write(destination, self.export_html())
                .with_context(|| format!("could not write {}", destination.display()))
        } else {
            // Through the store, so export also works on a backend that has no
            // file to copy.
            let text = self.store.export_jsonl(&self.id)?;
            std::fs::write(destination, text)
                .with_context(|| format!("could not export to {}", destination.display()))
        }
    }

    /// Renders the active branch as Markdown, for sharing.
    pub fn export_markdown(&self) -> String {
        let mut out = String::new();
        for message in self.messages() {
            match message {
                Message::User { content, .. } => {
                    out.push_str(&format!("## User\n\n{content}\n\n"));
                }
                Message::Assistant(assistant) => {
                    out.push_str(&format!("## Assistant\n\n{}\n\n", assistant.text()));
                }
                Message::ToolResult {
                    tool_name,
                    content,
                    is_error,
                    ..
                } => {
                    let label = if is_error { " (error)" } else { "" };
                    out.push_str(&format!(
                        "## Tool `{tool_name}`{label}\n\n```\n{content}\n```\n\n"
                    ));
                }
                Message::System { .. } => {}
            }
        }
        out
    }

    /// Renders the active branch as a standalone HTML page.
    pub fn export_html(&self) -> String {
        let mut body = String::new();
        for message in self.messages() {
            let (role, text) = match &message {
                Message::User { content, .. } => ("user", content.clone()),
                Message::Assistant(assistant) => ("assistant", assistant.text()),
                Message::ToolResult {
                    tool_name,
                    content,
                    is_error,
                    ..
                } => (
                    "tool",
                    format!(
                        "{}{}:\n{}",
                        if *is_error { "error " } else { "" },
                        tool_name,
                        content
                    ),
                ),
                Message::System { .. } => continue,
            };
            body.push_str(&format!(
                "<section><h2>{role}</h2><pre>{}</pre></section>\n",
                escape_html(&text)
            ));
        }
        let mut html = String::from(
            "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>wind-pi session</title>",
        );
        html.push_str("<style>body{font-family:system-ui,sans-serif;max-width:900px;margin:2rem auto}");
        html.push_str("pre{white-space:pre-wrap;background:#f6f8fa;padding:1rem;border-radius:6px}");
        html.push_str("section{margin:1.5rem 0}</style></head><body><h1>wind-pi session</h1>\n");
        html.push_str(&body);
        html.push_str("</body></html>\n");
        html
    }

    pub fn header(&self) -> &SessionHeader {
        &self.data.header
    }

    pub fn entry_count(&self) -> usize {
        self.data.entries.len()
    }

    /// Every entry as a depth-first tree row, for the interactive `/tree` panel.
    pub fn tree_rows(&self) -> Vec<TreeRow> {
        use std::collections::HashSet;
        let on_branch: HashSet<&str> = self.branch().iter().map(|entry| entry.id.as_str()).collect();
        let ids: HashSet<&str> = self.data.entries.iter().map(|entry| entry.id.as_str()).collect();
        let mut children: HashMap<&str, Vec<&SessionEntry>> = HashMap::new();
        let mut roots: Vec<&SessionEntry> = Vec::new();
        for entry in &self.data.entries {
            match entry.parent_id.as_deref() {
                Some(parent) if ids.contains(parent) => {
                    children.entry(parent).or_default().push(entry);
                }
                _ => roots.push(entry),
            }
        }
        let mut rows = Vec::new();
        let mut stack: Vec<(&SessionEntry, usize)> =
            roots.into_iter().rev().map(|entry| (entry, 0)).collect();
        while let Some((entry, depth)) = stack.pop() {
            rows.push(TreeRow {
                id: entry.id.clone(),
                depth,
                kind: entry_kind(&entry.data),
                summary: entry_summary(&entry.data),
                on_branch: on_branch.contains(entry.id.as_str()),
            });
            if let Some(kids) = children.get(entry.id.as_str()) {
                for kid in kids.iter().rev() {
                    stack.push((kid, depth + 1));
                }
            }
        }
        rows
    }

    /// Moves the active leaf to an existing entry, so later appends branch there.
    pub fn checkout(&mut self, id: &str) -> Result<()> {
        if !self.data.entries.iter().any(|entry| entry.id == id) {
            bail!("entry not found: {id}");
        }
        self.leaf = Some(id.to_string());
        self.data.header.leaf_id = Some(id.to_string());
        self.sync_header()?;
        Ok(())
    }

    /// One line per entry on the active branch, for `/tree`.
    pub fn branch_summary(&self) -> Vec<String> {
        self.branch()
            .into_iter()
            .map(|entry| {
                let detail = match &entry.data {
                    EntryData::Message { message } => match message {
                        Message::User { content, .. } => {
                            format!("user: {}", first_line(content, 60))
                        }
                        Message::Assistant(assistant) => {
                            format!("assistant: {}", first_line(&assistant.text(), 60))
                        }
                        Message::ToolResult { tool_name, .. } => format!("tool {tool_name}"),
                        Message::System { .. } => "system".to_string(),
                    },
                    EntryData::Compaction { summary, .. } => {
                        format!("compaction: {}", first_line(summary, 60))
                    }
                    EntryData::ModelChange { model_id, .. } => format!("model: {model_id}"),
                    EntryData::ThinkingLevelChange { thinking_level } => {
                        format!("thinking: {thinking_level}")
                    }
                    EntryData::BranchSummary { .. } => "branch summary".to_string(),
                    EntryData::Label { label } => format!("label: {label}"),
                    EntryData::SessionInfo { name } => format!("name: {name}"),
                    EntryData::PlanCreated { plan } => {
                        format!("plan: {} ({} steps)", plan.objective, plan.nodes.len())
                    }
                    EntryData::PlanNodeChanged {
                        node,
                        status,
                        attempt,
                        ..
                    } => format!("plan: {node} -> {} (attempt {attempt})", status.as_str()),
                    EntryData::PlanReplaced { reason, .. } => format!("plan: replanned ({reason})"),
                };
                format!("{}  {detail}", entry.id)
            })
            .collect()
    }

    /// The most recently modified session for `cwd`.
    pub fn last_session(sessions_dir: &Path, cwd: &Path) -> Result<Option<PathBuf>> {
        let store = JsonlStore::new(sessions_dir);
        let id = store.last(&cwd.to_string_lossy())?;
        Ok(id.and_then(|id| store.location(&id)))
    }

    /// Sessions for `cwd`, most recently modified first.
    pub fn list(sessions_dir: &Path, cwd: &Path) -> Result<Vec<SessionSummary>> {
        JsonlStore::new(sessions_dir).list(&cwd.to_string_lossy())
    }
}

/// The remote leaf when the store says another instance wrote first.
fn divergence(error: &anyhow::Error) -> Option<Option<String>> {
    match error.downcast_ref::<StoreError>() {
        Some(StoreError::Diverged { remote_leaf }) => Some(remote_leaf.clone()),
        _ => None,
    }
}

/// Walks parents from `leaf` back to the root, returning the active branch.
pub(super) fn branch_of<'a>(
    entries: &'a [SessionEntry],
    leaf: Option<&str>,
) -> Vec<&'a SessionEntry> {
    let by_id: HashMap<&str, &SessionEntry> = entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let mut chain = Vec::new();
    let mut current = leaf;
    while let Some(id) = current {
        let Some(entry) = by_id.get(id) else {
            break;
        };
        chain.push(*entry);
        current = entry.parent_id.as_deref();
    }
    chain.reverse();
    chain
}

/// Conversation messages on a branch; system entries and pre-compaction
/// history are skipped.
pub(super) fn messages_of(branch: &[&SessionEntry]) -> Vec<Message> {
    let compaction = branch.iter().rev().find_map(|entry| match &entry.data {
        EntryData::Compaction {
            summary,
            first_kept_entry_id,
            ..
        } => Some((summary.clone(), first_kept_entry_id.clone())),
        _ => None,
    });

    let mut messages = Vec::new();
    if let Some((summary, _)) = &compaction {
        messages.push(Message::User {
            content: format!("{}\n{summary}", crate::compaction::SUMMARY_PREFIX),
            images: Vec::new(),
            timestamp: 0,
        });
    }
    let keep_from = compaction.as_ref().map(|(_, id)| id.as_str());
    let mut keeping = compaction.is_none();
    for entry in branch {
        if !keeping {
            if Some(entry.id.as_str()) == keep_from {
                keeping = true;
            } else {
                continue;
            }
        }
        match &entry.data {
            EntryData::Message { message } => {
                if matches!(message, Message::System { .. }) {
                    continue;
                }
                messages.push(message.clone());
            }
            EntryData::BranchSummary { summary } => {
                messages.push(Message::User {
                    content: format!("Summary of the abandoned branch:\n{summary}"),
                    images: Vec::new(),
                    timestamp: 0,
                });
            }
            _ => {}
        }
    }
    messages
}

/// The latest `session_info` name on a branch.
pub(super) fn session_name(branch: &[&SessionEntry]) -> Option<String> {
    branch.iter().rev().find_map(|entry| match &entry.data {
        EntryData::SessionInfo { name } => Some(name.clone()),
        _ => None,
    })
}

/// Parses a whole session file, tolerating one torn trailing line.
pub(crate) fn read_session(path: &Path) -> Result<(SessionHeader, Vec<SessionEntry>)> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read {}", path.display()))?;
    let mut lines = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .peekable();
    let header_line = lines
        .next()
        .with_context(|| format!("{} is empty", path.display()))?;
    let header: SessionHeader = serde_json::from_str(header_line)
        .with_context(|| format!("could not parse the session header in {}", path.display()))?;
    if header.kind != "session" {
        bail!("{} is not a session file", path.display());
    }
    let mut entries = Vec::new();
    let mut index = 0usize;
    while let Some(line) = lines.next() {
        index += 1;
        let is_last = lines.peek().is_none();
        match serde_json::from_str::<SessionEntry>(line) {
            Ok(entry) => entries.push(entry),
            // A torn tail is what a concurrent append looks like from the
            // reader's side. Dropping the one unparseable trailing line beats
            // refusing to open the session at all; a broken line anywhere else
            // is still a real corruption error.
            Err(_) if is_last => break,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("could not parse entry {} in {}", index, path.display())
                });
            }
        }
    }
    Ok((header, entries))
}

/// Reads the first line of a session file, for listings and path discovery.
pub(super) fn read_header(path: &Path) -> Option<SessionHeader> {
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file).read_line(&mut line).ok()?;
    serde_json::from_str(line.trim()).ok()
}

fn slug(id: &str) -> String {
    id.chars()
        .filter(|character| *character != '-')
        .take(8)
        .collect()
}

fn short_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default(),
    );
    format!("{:08x}", hasher.finish() as u32)
}

fn session_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for (index, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
                + index as u128,
        );
        chunk.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// `YYYY-MM-DD_HH-MM-SS` in the machine's local time zone, used as the session
/// file name prefix so a directory listing reads as a timeline.
///
/// The header timestamp stays UTC ISO 8601 so a session file reads the same on
/// any machine; only the file name follows the user's clock.
fn file_stamp() -> String {
    let (year, month, day, hour, minute, second) = local_parts().unwrap_or_else(utc_parts);
    format!("{year:04}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}")
}

/// `YYYY-MM-DD` in the machine's local time zone, the name of the report folder
/// component output is written into.
pub(crate) fn today_stamp() -> String {
    let (year, month, day, _, _, _) = local_parts().unwrap_or_else(utc_parts);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Local wall clock on Windows.
#[cfg(windows)]
fn local_parts() -> Option<(i64, u32, u32, u32, u32, u32)> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut time: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut time) };
    Some((
        time.wYear as i64,
        time.wMonth as u32,
        time.wDay as u32,
        time.wHour as u32,
        time.wMinute as u32,
        time.wSecond as u32,
    ))
}

/// Local wall clock elsewhere.
#[cfg(unix)]
fn local_parts() -> Option<(i64, u32, u32, u32, u32, u32)> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs() as libc::time_t;
    let mut time: libc::tm = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::localtime_r(&seconds, &mut time) };
    if result.is_null() {
        return None;
    }
    Some((
        time.tm_year as i64 + 1900,
        time.tm_mon as u32 + 1,
        time.tm_mday as u32,
        time.tm_hour as u32,
        time.tm_min as u32,
        time.tm_sec as u32,
    ))
}

#[cfg(not(any(windows, unix)))]
fn local_parts() -> Option<(i64, u32, u32, u32, u32, u32)> {
    None
}

/// UTC fallback when the platform clock is unavailable.
fn utc_parts() -> (i64, u32, u32, u32, u32, u32) {
    let seconds = now_millis().div_euclid(1000);
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let seconds_of_day = seconds.rem_euclid(86_400);
    (
        year,
        month,
        day,
        (seconds_of_day / 3600) as u32,
        ((seconds_of_day % 3600) / 60) as u32,
        (seconds_of_day % 60) as u32,
    )
}

/// Formats Unix milliseconds as an ISO 8601 UTC timestamp.
fn ms_to_iso(milliseconds: i64) -> String {
    let seconds = milliseconds.div_euclid(1000);
    let millis = milliseconds.rem_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        seconds_of_day / 3600,
        (seconds_of_day % 3600) / 60,
        seconds_of_day % 60
    )
}

/// Parses the ISO 8601 timestamps written by `ms_to_iso`.
#[cfg(test)]
fn iso_to_ms(text: &str) -> Option<i64> {
    let text = text.strip_suffix('Z').unwrap_or(text);
    let (date, time) = text.split_once('T')?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let seconds_part = time_parts.next()?;
    let (second, millis): (i64, i64) = match seconds_part.split_once('.') {
        Some((second, fraction)) => {
            let millis = format!("{fraction:0<3}").chars().take(3).collect::<String>();
            (second.parse().ok()?, millis.parse().ok()?)
        }
        None => (seconds_part.parse().ok()?, 0),
    };
    let days = days_from_civil(year, month, day);
    Some(days * 86_400_000 + (hour * 3600 + minute * 60 + second) * 1000 + millis)
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

#[cfg(test)]
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = if month > 2 {
        month - 3
    } else {
        month + 9
    } as i64;
    let day_of_year = (153 * month_prime + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::types::{AssistantMessage, StopReason, Usage};

    fn user(text: &str) -> Message {
        Message::User {
            content: text.to_string(),
            images: Vec::new(),
            timestamp: now_millis(),
        }
    }

    fn assistant(text: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![crate::ai::types::Content::Text(text.to_string())],
            provider: "test".to_string(),
            model: "test-model".to_string(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: now_millis(),
        })
    }

    fn temp_dir(name: &str) -> PathBuf {
        crate::test_support::temp_dir(name)
    }

    #[test]
    fn iso_timestamps_round_trip() {
        for milliseconds in [0, 1_733_234_400_000, 1_733_234_400_123, 4_102_444_800_999] {
            let text = ms_to_iso(milliseconds);
            assert_eq!(iso_to_ms(&text), Some(milliseconds), "text: {text}");
        }
    }

    #[test]
    fn sessions_live_under_the_working_directory() {
        assert_eq!(
            SessionManager::default_sessions_dir(Path::new(r"D:\github\wind-pi")),
            Path::new(r"D:\github\wind-pi").join("sessions")
        );
    }

    #[test]
    fn session_files_are_named_by_date_time_and_id() {
        let dir = temp_dir("session-name");
        let session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        // The file sits directly in the session directory: no per-project folder.
        assert_eq!(session.path().parent(), Some(dir.as_path()));
        let name = session
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        // 2026-01-01_09-30-15_1a2b3c4d.jsonl
        assert!(name.ends_with(".jsonl"), "{name}");
        let stamp = name.trim_end_matches(".jsonl");
        let (head, id) = stamp.rsplit_once('_').expect("name ends with the session id");
        assert_eq!(id.len(), 8, "id: {id}");
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
        let (date, time) = head.split_once('_').expect("date then time");
        assert_eq!(date.len(), 10, "date: {date}");
        assert_eq!(&date[4..5], "-", "date: {date}");
        assert_eq!(&date[7..8], "-", "date: {date}");
        assert!(date[..4].chars().all(|c| c.is_ascii_digit()), "{date}");
        assert_eq!(time.len(), 8, "time: {time}");
        assert_eq!(&time[2..3], "-", "time: {time}");
        assert_eq!(&time[5..6], "-", "time: {time}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flat_listings_are_filtered_by_project() {
        let dir = temp_dir("session-flat");
        let mine = Path::new("/work/mine");
        let other = Path::new("/work/other");
        let ours = SessionManager::create(mine, &dir, None).unwrap();
        let theirs = SessionManager::create(other, &dir, None).unwrap();

        let summaries = SessionManager::list(&dir, mine).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].path, ours.path());
        assert_eq!(
            SessionManager::last_session(&dir, mine).unwrap(),
            Some(ours.path().to_path_buf())
        );
        // A session from another project must not be reachable by id prefix.
        assert!(SessionManager::find(&dir, mine, &theirs.header().id[..8]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn creates_appends_and_reopens_a_session() {
        let dir = temp_dir("session");
        let cwd = Path::new("/work/project");
        let mut session = SessionManager::create(cwd, &dir, None).unwrap();
        session.append_message(user("hello")).unwrap();
        session.append_message(assistant("hi")).unwrap();
        session
            .append_message(Message::ToolResult {
                tool_call_id: "call_1".to_string(),
                tool_name: "read".to_string(),
                content: "body".to_string(),
                images: Vec::new(),
                is_error: false,
                timestamp: now_millis(),
            })
            .unwrap();

        let path = session.path().to_path_buf();
        assert!(path.is_file());
        let reopened = SessionManager::open(&path).unwrap();
        let messages = reopened.messages();
        assert_eq!(messages.len(), 3);
        let crate::ai::types::Message::User { content, .. } = &messages[0] else {
            panic!("expected a user message");
        };
        assert_eq!(content, "hello");
        assert_eq!(reopened.entry_count(), 3);
        assert_eq!(reopened.header().cwd, cwd.to_string_lossy());

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""type":"message""#));
        assert!(text.contains(r#""role":"toolResult""#));
        assert!(text.contains(r#""version":4"#));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeps_system_prompts_out_of_the_transcript() {
        let dir = temp_dir("session-system");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        session
            .append_message(Message::System {
                content: "you are a test".to_string(),
                timestamp: now_millis(),
            })
            .unwrap();
        session.append_message(user("hello")).unwrap();
        assert_eq!(session.messages().len(), 1);
        assert_eq!(session.system_prompt().as_deref(), Some("you are a test"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_sessions_and_finds_the_latest() {
        let dir = temp_dir("session-list");
        let cwd = Path::new("/work");
        let mut first = SessionManager::create(cwd, &dir, None).unwrap();
        first.append_message(user("first")).unwrap();
        first.set_name("my session").unwrap();
        assert_eq!(first.name().as_deref(), Some("my session"));

        std::thread::sleep(std::time::Duration::from_millis(5));
        let mut second = SessionManager::create(cwd, &dir, None).unwrap();
        second.append_message(user("second")).unwrap();

        let latest = SessionManager::last_session(&dir, cwd).unwrap().unwrap();
        assert_eq!(latest, second.path());
        let summaries = SessionManager::list(&dir, cwd).unwrap();
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].path, second.path());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn branch_walks_parents() {
        let dir = temp_dir("session-branch");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        session.append_message(user("one")).unwrap();
        session.append_message(assistant("two")).unwrap();
        let branch: Vec<&str> = session
            .branch()
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(branch.len(), 2);
        assert_eq!(session.branch()[0].parent_id, None);
        assert_eq!(
            session.branch()[1].parent_id.as_deref(),
            Some(branch[0])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_a_known_good_session() {
        let dir = temp_dir("session-read");
        let path = dir.join("sample.jsonl");
        let lines = [
            r#"{"type":"session","version":3,"id":"uuid","timestamp":"2024-12-03T14:00:00.000Z","cwd":"/project"}"#,
            r#"{"type":"message","id":"a1","parentId":null,"timestamp":"2024-12-03T14:00:01.000Z","message":{"role":"user","content":"Hello","timestamp":1733234401000}}"#,
            r#"{"type":"message","id":"b2","parentId":"a1","timestamp":"2024-12-03T14:00:02.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Hi!"}],"api":"anthropic-messages","provider":"anthropic","model":"claude","usage":{"input":1,"output":2,"cacheRead":0,"cacheWrite":0,"totalTokens":3,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},"stopReason":"stop","timestamp":1733234402000}}"#,
            r#"{"type":"model_change","id":"c3","parentId":"b2","timestamp":"2024-12-03T14:05:00.000Z","provider":"openai","modelId":"gpt-4o"}"#,
        ];
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        let session = SessionManager::open(&path).unwrap();
        assert_eq!(session.messages().len(), 2);
        assert_eq!(session.header().id, "uuid");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod fork_tests {
    use super::*;
    use crate::ai::types::Message;

    #[test]
    fn forks_a_session_and_finds_it_by_id() {
        let dir = crate::test_support::temp_dir("session-fork");
        let cwd = Path::new("/work");
        let mut source = SessionManager::create(cwd, &dir, None).unwrap();
        source
            .append_message(Message::User {
                content: "hello".to_string(),
                images: Vec::new(),
                timestamp: 1,
            })
            .unwrap();

        let fork = SessionManager::fork(source.path(), cwd, &dir).unwrap();
        assert_ne!(fork.header().id, source.header().id);
        assert_eq!(
            fork.header().parent_session.as_deref(),
            Some(source.path().to_string_lossy().as_ref())
        );
        assert_eq!(fork.messages().len(), 1);

        let found = SessionManager::find(&dir, cwd, &fork.header().id[..8]).unwrap();
        assert_eq!(found, fork.path());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forks_at_a_user_entry() {
        let dir = crate::test_support::temp_dir("session-fork-at");
        let cwd = Path::new("/work");
        let mut source = SessionManager::create(cwd, &dir, None).unwrap();
        source
            .append_message(Message::User {
                content: "first".to_string(),
                images: Vec::new(),
                timestamp: 1,
            })
            .unwrap();
        let first = source.branch()[0].id.clone();
        source
            .append_message(Message::User {
                content: "second".to_string(),
                images: Vec::new(),
                timestamp: 2,
            })
            .unwrap();

        let fork = SessionManager::fork_at(source.path(), cwd, &dir, &first).unwrap();
        assert_eq!(fork.branch().len(), 1);
        assert_eq!(fork.messages().len(), 1);
        let Message::User { content, .. } = &fork.messages()[0] else {
            panic!("expected a user message");
        };
        assert_eq!(content, "first");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod compaction_tests {
    use super::*;
    use crate::ai::types::Message;

    #[test]
    fn compaction_rebuilds_the_transcript() {
        let dir = crate::test_support::temp_dir("session-compaction");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        for index in 0..5 {
            session
                .append_message(Message::User {
                    content: format!("message {index}"),
                    images: Vec::new(),
                    timestamp: index as i64,
                })
                .unwrap();
        }
        let rebuilt = session.apply_compaction("summary text", 0, 100).unwrap();
        assert_eq!(rebuilt.len(), 2, "expected summary plus the last message");
        let Message::User { content, .. } = &rebuilt[0] else {
            panic!("expected the summary message");
        };
        assert!(content.contains("summary text"));
        assert_eq!(
            rebuilt[1],
            Message::User {
                content: "message 4".to_string(),
                images: Vec::new(),
                timestamp: 4
            }
        );

        let reopened = SessionManager::open(session.path()).unwrap();
        assert_eq!(reopened.messages(), rebuilt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compaction_keeps_recent_messages_by_budget() {
        let dir = crate::test_support::temp_dir("session-compaction-budget");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        for index in 0..3 {
            session
                .append_message(Message::User {
                    content: "x".repeat(4_000),
                    images: Vec::new(),
                    timestamp: index,
                })
                .unwrap();
        }
        // 4 000 ASCII characters are about 1 000 tokens each, so a 1 500 token
        // budget keeps the newest two.
        let rebuilt = session.apply_compaction("summary", 1_500, 12_000).unwrap();
        assert_eq!(rebuilt.len(), 3, "summary plus the last two messages");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;
    use crate::ai::types::Message;

    #[test]
    fn exports_jsonl_and_html() {
        let dir = crate::test_support::temp_dir("session-export");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        session
            .append_message(Message::User {
                content: "hello <world>".to_string(),
                images: Vec::new(),
                timestamp: 1,
            })
            .unwrap();

        let jsonl = dir.join("out.jsonl");
        session.export_to(&jsonl).unwrap();
        assert!(std::fs::read_to_string(&jsonl).unwrap().contains("hello <world>"));

        let html = dir.join("out.html");
        session.export_to(&html).unwrap();
        let text = std::fs::read_to_string(&html).unwrap();
        assert!(text.contains("&lt;world&gt;"));
        assert!(text.contains("<h2>user</h2>"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn first_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let truncated: String = line.chars().take(max_chars).collect();
    format!("{truncated}...")
}

#[cfg(test)]
mod tree_tests {
    use super::*;
    use crate::ai::types::Message;

    #[test]
    fn checkout_moves_the_active_leaf() {
        let dir = crate::test_support::temp_dir("session-tree");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        for index in 0..3 {
            session
                .append_message(Message::User {
                    content: format!("message {index}"),
                    images: Vec::new(),
                    timestamp: index,
                })
                .unwrap();
        }
        let first = session.branch()[0].id.clone();
        session.checkout(&first).unwrap();
        assert_eq!(session.messages().len(), 1);
        assert_eq!(session.branch().len(), 1);
        assert!(session.checkout("missing").is_err());

        // A checkout survives a restart instead of falling back to the file tail.
        let path = session.path().to_path_buf();
        let reopened = SessionManager::open(&path).unwrap();
        assert_eq!(reopened.branch().len(), 1);
        assert_eq!(reopened.branch()[0].id, first);

        // Appending after the checkout makes the new entry the leaf again.
        let mut session = reopened;
        session
            .append_message(Message::User {
                content: "after checkout".to_string(),
                images: Vec::new(),
                timestamp: 9,
            })
            .unwrap();
        let reopened = SessionManager::open(&path).unwrap();
        assert_eq!(reopened.branch().len(), 2);
        assert_eq!(reopened.branch()[0].id, first);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tree_rows_tests {
    use super::*;

    #[test]
    fn lists_every_entry_with_depth_and_branch_marker() {
        let dir = crate::test_support::temp_dir("session-tree-rows");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        for index in 0..3 {
            session
                .append_message(Message::User {
                    content: format!("message {index}"),
                    images: Vec::new(),
                    timestamp: index,
                })
                .unwrap();
        }
        let first = session.branch()[0].id.clone();
        session.checkout(&first).unwrap();
        session
            .append_message(Message::Assistant(crate::ai::types::AssistantMessage {
                content: vec![crate::ai::types::Content::Text("branch reply".to_string())],
                provider: "p".to_string(),
                model: "m".to_string(),
                usage: crate::ai::types::Usage::default(),
                stop_reason: crate::ai::types::StopReason::Stop,
                error_message: None,
                timestamp: 9,
            }))
            .unwrap();

        let rows = session.tree_rows();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].kind, "user");
        assert_eq!(rows[0].depth, 0);
        assert!(rows[0].on_branch);
        assert!(rows.iter().any(|row| row.kind == "assistant" && row.on_branch));
        let off_branch: Vec<&TreeRow> = rows.iter().filter(|row| !row.on_branch).collect();
        assert_eq!(off_branch.len(), 2);
        assert_eq!(off_branch[0].depth, 1);
        assert_eq!(off_branch[1].depth, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod branch_summary_tests {
    use super::*;
    use crate::ai::types::Message;

    #[test]
    fn branch_summary_replaces_the_abandoned_branch() {
        let dir = crate::test_support::temp_dir("session-branch-summary");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        for index in 0..3 {
            session
                .append_message(Message::User {
                    content: format!("message {index}"),
                    images: Vec::new(),
                    timestamp: index,
                })
                .unwrap();
        }
        let target = session.branch()[0].id.clone();
        let abandoned = session.abandoned_messages(&target);
        assert_eq!(abandoned.len(), 2);

        session.checkout(&target).unwrap();
        session.apply_branch_summary("explored two and three").unwrap();
        let messages = session.messages();
        assert_eq!(messages.len(), 2);
        let Message::User { content, .. } = &messages[1] else {
            panic!("expected the summary message");
        };
        assert!(content.contains("abandoned branch"));
        assert!(content.contains("explored two and three"));

        let reopened = SessionManager::open(session.path()).unwrap();
        assert_eq!(reopened.messages().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Guards for concurrent use: a second instance appending while this one reads,
/// and creation that must never truncate a file someone else just made.
#[cfg(test)]
mod hardening_tests {
    use super::*;
    use crate::ai::types::Message;

    fn temp_dir(name: &str) -> PathBuf {
        crate::test_support::temp_dir(name)
    }

    fn user(text: &str) -> Message {
        Message::User {
            content: text.to_string(),
            images: Vec::new(),
            timestamp: now_millis(),
        }
    }

    #[test]
    fn a_torn_last_line_is_dropped() {
        let dir = temp_dir("session-torn-tail");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        session.append_message(user("kept")).unwrap();
        let path = session.path().to_path_buf();
        drop(session);

        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("{\"id\":\"half\",\"parentId\":\"x\",\"timestamp\":\"t\",\"type\":\"mess");
        std::fs::write(&path, text).unwrap();

        let reopened = SessionManager::open(&path).unwrap();
        assert_eq!(reopened.messages().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_line_in_the_middle_is_still_an_error() {
        let dir = temp_dir("session-broken-middle");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        session.append_message(user("one")).unwrap();
        session.append_message(user("two")).unwrap();
        let path = session.path().to_path_buf();
        drop(session);

        let text = std::fs::read_to_string(&path).unwrap();
        let mut lines: Vec<&str> = text.lines().collect();
        lines.insert(1, "{broken");
        std::fs::write(&path, lines.join("\n")).unwrap();

        assert!(SessionManager::open(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_never_truncates_an_existing_file() {
        let dir = temp_dir("session-create-exclusive");
        let mut created = Vec::new();
        for _ in 0..64 {
            created.push(SessionManager::create(Path::new("/work"), &dir, None).unwrap());
        }
        let unique: std::collections::HashSet<PathBuf> = created
            .iter()
            .map(|session| session.path().to_path_buf())
            .collect();
        assert_eq!(unique.len(), created.len());
        for session in &created {
            let text = std::fs::read_to_string(session.path()).unwrap();
            assert_eq!(text.lines().count(), 1, "only the header is written");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewrite_leaves_no_temp_file() {
        let dir = temp_dir("session-rewrite-temp");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        session.append_message(user("one")).unwrap();
        session.append_message(user("two")).unwrap();
        let first = session.branch()[0].id.clone();
        session.checkout(&first).unwrap();
        session.append_message(user("three")).unwrap();

        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A write that loses the compare-and-swap continues in a fork instead of
/// failing, which is what makes several instances on one project usable.
#[cfg(test)]
mod fork_on_divergence_tests {
    use super::*;
    use crate::session::SqliteStore;

    fn user(text: &str) -> Message {
        Message::User {
            content: text.to_string(),
            images: Vec::new(),
            timestamp: 0,
        }
    }

    #[test]
    fn a_diverged_write_continues_on_a_fork_of_the_other_branch() {
        let dir = crate::test_support::temp_dir("session-fork-divergence");
        let db = dir.join("sessions.db");
        let store: Arc<dyn SessionStore> = Arc::new(SqliteStore::open(&db).unwrap());
        let mut first = SessionManager::create_with(store.clone(), Path::new("/work"), None).unwrap();
        let mut second = SessionManager::open_with(store.clone(), first.id()).unwrap();

        first.append_message(user("from the first instance")).unwrap();
        // `second` still holds the version from before that append.
        second.append_message(user("from the second instance")).unwrap();

        let notice = second.take_fork_notice().expect("the write forked");
        assert_eq!(notice.from, *first.id());
        assert_eq!(second.id(), &notice.to);
        assert_ne!(second.id(), first.id());

        // The fork carries the other instance's branch plus this write.
        assert_eq!(second.messages().len(), 2);
        // The session the first instance owns is untouched.
        let reloaded = SessionManager::open_with(store.clone(), first.id()).unwrap();
        assert_eq!(reloaded.messages().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_without_a_divergence_leaves_no_notice() {
        let dir = crate::test_support::temp_dir("session-no-divergence");
        let db = dir.join("sessions.db");
        let store: Arc<dyn SessionStore> = Arc::new(SqliteStore::open(&db).unwrap());
        let mut session = SessionManager::create_with(store, Path::new("/work"), None).unwrap();
        session.append_message(user("first")).unwrap();
        session.append_message(user("second")).unwrap();
        assert_eq!(session.take_fork_notice(), None);
        assert_eq!(session.messages().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The plan is persisted as entries, so opening a session must rebuild it.
#[cfg(test)]
mod plan_entry_tests {
    use super::*;
    use crate::agent::plan::{NodeKind, NodeStatus, Plan, PlanNode};

    fn node(id: &str, depends_on: &[&str]) -> PlanNode {
        PlanNode {
            id: id.to_string(),
            title: format!("step {id}"),
            kind: NodeKind::Step,
            status: NodeStatus::Pending,
            attempt: 0,
            max_attempts: 2,
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
            tool_hint: None,
            blocked: None,
            result: None,
        }
    }

    #[test]
    fn a_plan_replays_from_the_entries() {
        let dir = crate::test_support::temp_dir("session-plan-replay");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        let mut plan = Plan::new("audit the host", vec![node("a", &[]), node("b", &["a"])]);
        session.start_plan(&plan).unwrap();

        plan.start("a");
        session.record_plan_node(plan.node("a").unwrap()).unwrap();
        plan.complete("a", "ok");
        session.record_plan_node(plan.node("a").unwrap()).unwrap();

        let reopened = SessionManager::open(session.path()).unwrap();
        let replayed = reopened.plan().expect("the plan survives a reopen");
        assert_eq!(replayed.objective, "audit the host");
        assert_eq!(replayed.nodes[0].status, NodeStatus::Done);
        assert_eq!(replayed.nodes[1].status, NodeStatus::Ready);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_running_node_is_ready_after_a_reload() {
        let dir = crate::test_support::temp_dir("session-plan-running");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        let mut plan = Plan::new("objective", vec![node("a", &[])]);
        session.start_plan(&plan).unwrap();
        plan.start("a");
        session.record_plan_node(plan.node("a").unwrap()).unwrap();

        let reopened = SessionManager::open(session.path()).unwrap();
        let replayed = reopened.plan().unwrap();
        assert_eq!(
            replayed.nodes[0].status,
            NodeStatus::Ready,
            "a half-run step has to be redone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fork_carries_the_plan() {
        let dir = crate::test_support::temp_dir("session-plan-fork");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        let plan = Plan::new("objective", vec![node("a", &[])]);
        session.start_plan(&plan).unwrap();

        let forked = SessionManager::fork(session.path(), Path::new("/work"), &dir).unwrap();
        assert_eq!(forked.plan().unwrap().objective, "objective");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replacement_plan_supersedes_the_old_one() {
        let dir = crate::test_support::temp_dir("session-plan-replace");
        let mut session = SessionManager::create(Path::new("/work"), &dir, None).unwrap();
        session
            .start_plan(&Plan::new("first", vec![node("a", &[])]))
            .unwrap();
        let mut second = Plan::new("second", vec![node("x", &[])]);
        second.revision = 1;
        session.replace_plan(&second, "the first approach failed").unwrap();

        let replayed = SessionManager::open(session.path()).unwrap().plan().unwrap();
        assert_eq!(replayed.objective, "second");
        assert_eq!(replayed.revision, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
