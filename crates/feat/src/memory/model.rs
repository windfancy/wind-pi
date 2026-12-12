//! Data shapes for the four memory layers.
//!
//! All fields added after the first release are `#[serde(default)]` so an old
//! JSONL line still parses. Timestamps are milliseconds since the epoch, the
//! same unit every other wind-pi timestamp uses.

use serde::{Deserialize, Serialize};

use super::MemoryScope;

/// What kind of knowledge a long-term fact holds. `Fact` is the default so a
/// legacy entry (which had no kind) keeps its meaning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    Habit,
    Convention,
    Experience,
    #[default]
    Fact,
}

impl MemoryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Habit => "habit",
            Self::Convention => "convention",
            Self::Experience => "experience",
            Self::Fact => "fact",
        }
    }
}

/// Where a fact came from. Kept structured here and flattened into the legacy
/// `source: String` when written to `memory.jsonl`, so old readers still work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRef {
    pub session_id: String,
    pub date: String,
    pub turn: usize,
    /// `user` for `/remember`, `extract` for model proposals.
    pub kind: String,
}

impl SourceRef {
    pub fn user() -> Self {
        Self {
            session_id: String::new(),
            date: String::new(),
            turn: 0,
            kind: "user".to_string(),
        }
    }

    /// The legacy string form: `session:<id>#<turn>` (or `user`).
    pub fn as_legacy(&self) -> String {
        if self.session_id.is_empty() {
            self.kind.clone()
        } else {
            format!("session:{}#{}", self.session_id, self.turn)
        }
    }
}

/// One notable moment inside a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyTurn {
    pub turn: usize,
    pub note: String,
}

/// L1: the short-term summary of one session, stored beside its raw transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMemory {
    pub session_id: String,
    pub created: i64,
    pub updated: i64,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub key_turns: Vec<KeyTurn>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub source_messages: usize,
}

impl SessionMemory {
    pub fn new(session_id: impl Into<String>, now: i64) -> Self {
        Self {
            session_id: session_id.into(),
            created: now,
            updated: now,
            goal: String::new(),
            outcome: String::new(),
            decisions: Vec::new(),
            open_questions: Vec::new(),
            artifacts: Vec::new(),
            key_turns: Vec::new(),
            keywords: Vec::new(),
            source_messages: 0,
        }
    }
}

/// One line in the daily session list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailySessionLine {
    pub session_id: String,
    pub one_line: String,
}

/// L2: one day's summary. Serialised to a Markdown file with fixed headings so
/// it can be edited by hand; this struct is the in-memory form the parser fills.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DailyMemory {
    pub date: String,
    pub sessions: Vec<DailySessionLine>,
    pub highlights: Vec<String>,
    pub decisions: Vec<String>,
    pub carried_forward: Vec<String>,
    /// Ids of long-term facts promoted out of this day.
    pub promoted: Vec<String>,
    pub updated: i64,
}

impl DailyMemory {
    pub fn new(date: impl Into<String>, now: i64) -> Self {
        Self {
            date: date.into(),
            sessions: Vec::new(),
            highlights: Vec::new(),
            decisions: Vec::new(),
            carried_forward: Vec::new(),
            promoted: Vec::new(),
            updated: now,
        }
    }

    /// Appends lines that are not already present, preserving order.
    pub fn merge_lines(target: &mut Vec<String>, incoming: &[String]) {
        for line in incoming {
            if !target.iter().any(|existing| existing == line) {
                target.push(line.clone());
            }
        }
    }
}

/// One failed evaluation kept for a later retry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalRetry {
    pub source: String,
    pub reason: String,
    pub attempted_at: i64,
}

/// Where the evaluator stopped reading the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalCursor {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub last_session_id: String,
    #[serde(default)]
    pub last_turn: usize,
    #[serde(default)]
    pub last_message_index: usize,
    #[serde(default)]
    pub last_eval_at: i64,
    #[serde(default)]
    pub retry_queue: Vec<EvalRetry>,
}

fn default_schema_version() -> u32 {
    1
}

impl Default for EvalCursor {
    fn default() -> Self {
        Self {
            schema_version: 1,
            last_session_id: String::new(),
            last_turn: 0,
            last_message_index: 0,
            last_eval_at: 0,
            retry_queue: Vec::new(),
        }
    }
}

/// One proposed change to the long-term store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum LongTermOp {
    Add {
        text: String,
        #[serde(default)]
        kind: MemoryKind,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        scope: MemoryScope,
    },
    Update {
        id: String,
        text: String,
        #[serde(default)]
        kind: Option<MemoryKind>,
        #[serde(default)]
        tags: Option<Vec<String>>,
    },
    Delete {
        id: String,
        #[serde(default)]
        reason: String,
    },
}

/// A patch for the current session's L1 summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPatch {
    #[serde(default)]
    pub goal: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub open_questions: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub key_turns: Vec<KeyTurn>,
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// A patch for today's L2 summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyPatch {
    #[serde(default)]
    pub highlights: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub carried_forward: Vec<String>,
}

/// Something the model chose not to store, with the reason. Kept for audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipItem {
    pub what: String,
    pub reason: String,
}

/// The complete result of one evaluation call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluation {
    #[serde(default)]
    pub long_term: Vec<LongTermOp>,
    #[serde(default)]
    pub session: Option<SessionPatch>,
    #[serde(default)]
    pub daily: Option<DailyPatch>,
    #[serde(default)]
    pub skip: Vec<SkipItem>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_entry_shape_still_deserialises() {
        let line = r#"{"id":"m1","text":"fact","created":1,"source":"user","scope":"project"}"#;
        let entry: super::super::MemoryEntry = serde_json::from_str(line).unwrap();
        assert_eq!(entry.text, "fact");
        assert_eq!(entry.kind, MemoryKind::Fact);
        assert!(!entry.pinned);
    }

    #[test]
    fn source_ref_keeps_the_legacy_string_form() {
        let user = SourceRef::user();
        assert_eq!(user.as_legacy(), "user");
        let session = SourceRef {
            session_id: "abc".to_string(),
            date: "2026-12-12".to_string(),
            turn: 3,
            kind: "extract".to_string(),
        };
        assert_eq!(session.as_legacy(), "session:abc#3");
    }

    #[test]
    fn daily_merge_deduplicates_and_keeps_order() {
        let mut target = vec!["a".to_string(), "b".to_string()];
        DailyMemory::merge_lines(&mut target, &["b".to_string(), "c".to_string()]);
        assert_eq!(target, vec!["a", "b", "c"]);
    }

    #[test]
    fn cursor_defaults_to_schema_one() {
        let cursor: EvalCursor = serde_json::from_str("{}").unwrap();
        assert_eq!(cursor.schema_version, 1);
        assert!(cursor.retry_queue.is_empty());
    }

    #[test]
    fn evaluation_accepts_an_empty_reply() {
        let evaluation: Evaluation = serde_json::from_str("{}").unwrap();
        assert!(evaluation.long_term.is_empty());
        assert!(evaluation.session.is_none());
    }

    #[test]
    fn long_term_ops_use_tagged_shape() {
        let op: LongTermOp = serde_json::from_str(
            r#"{"op":"add","text":"use cargo test","kind":"convention","tags":["build"]}"#,
        )
        .unwrap();
        match op {
            LongTermOp::Add { kind, .. } => assert_eq!(kind, MemoryKind::Convention),
            other => panic!("unexpected op: {other:?}"),
        }
    }
}
