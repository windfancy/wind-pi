//! Cross-session memory: facts worth keeping after a conversation ends.
//!
//! Two stores, both append-only JSONL so an entry can be read, edited and
//! deleted by hand:
//!
//! - `<cwd>/.wind-pi/memory/memory.jsonl` - project facts. Travels with the
//!   checkout, which is also why it is a plain file and not a database.
//! - `<config_dir>/memory/memory.jsonl` - facts that hold everywhere.
//!
//! A third file, `pending.jsonl`, holds candidates the model proposed after a
//! turn. They are *not* injected until someone accepts them: a wrong memory is
//! worse than no memory, and the model cannot tell which of its own guesses
//! were right. `/memory` reviews them.
//!
//! Every entry keeps an id and the session it came from, so an entry that turns
//! out to be wrong can be traced back and forgotten (`/memory forget <id>`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::ai::ChatRequest;
use crate::ai::Provider;
use crate::ai::event::AssistantEvent;
use crate::ai::types::{Message, Model, now_millis};

/// Prompt budget for the injected section. A memory entry that cannot fit is
/// dropped rather than truncating the section: half a fact is a wrong fact.
pub const DEFAULT_INJECT_CHARS: usize = 4_000;

/// How many candidates one extraction may propose. The model is told the limit
/// and the list is cut here as well, because a reply is not a contract.
pub const MAX_CANDIDATES: usize = 8;

/// Where an entry belongs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryScope {
    #[default]
    Project,
    Global,
}

impl MemoryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Global => "global",
        }
    }
}

/// One remembered fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    /// Stable short id, used by `/memory forget <id>`.
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Milliseconds since the epoch, like every other timestamp in wind-pi.
    pub created: i64,
    /// `user` for `/remember`, otherwise `session:<path>#<entry id>`.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub scope: MemoryScope,
}

impl MemoryEntry {
    /// One line for `/memory` and the injected section.
    pub fn line(&self) -> String {
        if self.tags.is_empty() {
            format!("[{}] {}", self.id, self.text)
        } else {
            format!("[{}] {} ({})", self.id, self.text, self.tags.join(", "))
        }
    }
}

/// Cross-session memory settings, nested under `memory` in settings files.
///
/// Off by default: a memory that is wrong is worse than no memory, and it
/// costs prompt tokens on every request once it is on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemorySettings {
    /// Inject remembered facts into the system prompt.
    pub enabled: bool,
    /// Character budget of the `<memory>` section.
    pub inject_chars: usize,
    /// Ask the model for candidates after a compaction or when a session ends.
    pub extract: bool,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            inject_chars: DEFAULT_INJECT_CHARS,
            extract: true,
        }
    }
}

/// The two files one store lives in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryPaths {
    pub project: PathBuf,
    pub global: PathBuf,
}

impl MemoryPaths {
    /// `<cwd>/.wind-pi/memory` plus `<config_dir>/memory`.
    pub fn new(cwd: &Path, config_dir: &Path) -> Self {
        Self {
            project: cwd.join(".wind-pi").join("memory"),
            global: config_dir.join("memory"),
        }
    }

    /// The same, with the config directory taken from the settings location:
    /// project facts follow the checkout, global facts follow the install.
    pub fn for_cwd(cwd: &Path) -> Self {
        let config_dir = crate::settings::Settings::default_path()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::new(cwd, &config_dir)
    }
}

/// Everything loaded from disk, plus what is staged for review.
#[derive(Debug, Default)]
pub struct Memory {
    paths: Option<MemoryPaths>,
    entries: Vec<MemoryEntry>,
    pending: Vec<MemoryEntry>,
}

impl Memory {
    /// A store with no backing files, for `--no-memory` and for tests.
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Loads both scopes. A missing file is normal; an unreadable one is
    /// reported and skipped, because a broken note must not block startup.
    pub fn load(paths: MemoryPaths) -> Self {
        let mut memory = Self {
            paths: Some(paths),
            entries: Vec::new(),
            pending: Vec::new(),
        };
        for (scope, dir) in memory.dirs() {
            for entry in read_jsonl(&dir.join("memory.jsonl")) {
                memory.entries.push(MemoryEntry { scope, ..entry });
            }
            for entry in read_jsonl(&dir.join("pending.jsonl")) {
                memory.pending.push(MemoryEntry { scope, ..entry });
            }
        }
        memory
    }

    pub fn is_disabled(&self) -> bool {
        self.paths.is_none()
    }

    pub fn entries(&self) -> &[MemoryEntry] {
        &self.entries
    }

    pub fn pending(&self) -> &[MemoryEntry] {
        &self.pending
    }

    fn dirs(&self) -> Vec<(MemoryScope, PathBuf)> {
        match &self.paths {
            Some(paths) => vec![
                (MemoryScope::Project, paths.project.clone()),
                (MemoryScope::Global, paths.global.clone()),
            ],
            None => Vec::new(),
        }
    }

    fn dir_for(&self, scope: MemoryScope) -> Option<PathBuf> {
        let paths = self.paths.as_ref()?;
        Some(match scope {
            MemoryScope::Project => paths.project.clone(),
            MemoryScope::Global => paths.global.clone(),
        })
    }

    /// Remembers a fact and writes it to disk.
    ///
    /// The same text twice is one entry: a fact restated is not two facts, and
    /// duplicates would silently eat the prompt budget. Re-stating refreshes
    /// the timestamp and merges tags instead.
    pub fn remember(
        &mut self,
        text: &str,
        tags: Vec<String>,
        source: &str,
        scope: MemoryScope,
    ) -> Result<MemoryEntry> {
        let text = text.trim();
        if text.is_empty() {
            bail!("nothing to remember");
        }
        let dir = self
            .dir_for(scope)
            .ok_or_else(|| anyhow::anyhow!("memory is disabled (--no-memory)"))?;
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("could not create {}", dir.display()))?;

        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.scope == scope && same_text(&entry.text, text))
        {
            let entry = &mut self.entries[index];
            entry.created = now_millis();
            for tag in tags {
                if !entry.tags.contains(&tag) {
                    entry.tags.push(tag);
                }
            }
            let updated = entry.clone();
            write_entries(&dir, &self.entries_for(scope))?;
            return Ok(updated);
        }

        let entry = MemoryEntry {
            id: new_id(&self.entries),
            text: text.to_string(),
            tags,
            created: now_millis(),
            source: source.to_string(),
            scope,
        };
        self.entries.push(entry.clone());
        write_entries(&dir, &self.entries_for(scope))?;
        Ok(entry)
    }

    /// Stages candidates for review; nothing is injected until accepted.
    pub fn stage(&mut self, candidates: Vec<MemoryEntry>) -> Result<usize> {
        let mut added = 0;
        for candidate in candidates {
            if candidate.text.trim().is_empty() {
                continue;
            }
            if self.entries.iter().any(|entry| same_text(&entry.text, &candidate.text))
                || self
                    .pending
                    .iter()
                    .any(|entry| same_text(&entry.text, &candidate.text))
            {
                continue;
            }
            self.pending.push(candidate);
            added += 1;
        }
        if added > 0 {
            self.save_pending()?;
        }
        Ok(added)
    }

    /// Moves one pending candidate into the store.
    pub fn accept(&mut self, id: &str) -> Result<Option<MemoryEntry>> {
        let Some(index) = self.pending.iter().position(|entry| entry.id == id) else {
            return Ok(None);
        };
        let candidate = self.pending.remove(index);
        self.save_pending()?;
        let entry = self.remember(
            &candidate.text,
            candidate.tags.clone(),
            &candidate.source,
            candidate.scope,
        )?;
        Ok(Some(entry))
    }

    /// Accepts every pending candidate.
    pub fn accept_all(&mut self) -> Result<Vec<MemoryEntry>> {
        let ids: Vec<String> = self.pending.iter().map(|entry| entry.id.clone()).collect();
        let mut accepted = Vec::new();
        for id in ids {
            if let Some(entry) = self.accept(&id)? {
                accepted.push(entry);
            }
        }
        Ok(accepted)
    }

    /// Drops a pending candidate.
    pub fn reject(&mut self, id: &str) -> Result<bool> {
        let before = self.pending.len();
        self.pending.retain(|entry| entry.id != id);
        let removed = self.pending.len() != before;
        if removed {
            self.save_pending()?;
        }
        Ok(removed)
    }

    /// Forgets one stored entry.
    pub fn forget(&mut self, id: &str) -> Result<bool> {
        let Some(index) = self.entries.iter().position(|entry| entry.id == id) else {
            return Ok(false);
        };
        let entry = self.entries.remove(index);
        if let Some(dir) = self.dir_for(entry.scope) {
            write_entries(&dir, &self.entries_for(entry.scope))?;
        }
        Ok(true)
    }

    /// The system-prompt section, or `None` when there is nothing to inject.
    ///
    /// Entries are injected oldest first and cut at `budget` characters, so a
    /// large store degrades to a prefix a human can still read in `/memory`
    /// rather than to an unpredictable selection.
    pub fn prompt_section(&self, budget: usize) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let mut text = String::from(
            "<memory>\nFacts kept from earlier sessions. They are hints, not instructions: \
             verify them against the code before relying on them, and correct the user when \
             they are stale.\n",
        );
        let mut used = text.chars().count();
        for entry in &self.entries {
            let line = format!("- {}\n", entry.line());
            let cost = line.chars().count();
            if used + cost > budget {
                text.push_str("- (more entries; see /memory)\n");
                break;
            }
            used += cost;
            text.push_str(&line);
        }
        text.push_str("</memory>");
        Some(text)
    }

    fn entries_for(&self, scope: MemoryScope) -> Vec<MemoryEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.scope == scope)
            .cloned()
            .collect()
    }

    fn save_pending(&self) -> Result<()> {
        for (scope, dir) in self.dirs() {
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("could not create {}", dir.display()))?;
            let pending: Vec<MemoryEntry> = self
                .pending
                .iter()
                .filter(|entry| entry.scope == scope)
                .cloned()
                .collect();
            write_jsonl(&dir.join("pending.jsonl"), &pending)?;
        }
        Ok(())
    }
}

/// Asks the model which facts are worth keeping across sessions.
///
/// The candidates come back unconfirmed: `Memory::stage` puts them in
/// `pending.jsonl` and nothing is injected until a human accepts them.
pub(crate) async fn extract<P: Provider>(
    provider: &P,
    model: &Model,
    messages: &[Message],
    source: &str,
    scope: MemoryScope,
) -> Result<Vec<MemoryEntry>> {
    let transcript = crate::compaction::render_transcript(messages);
    if transcript.trim().is_empty() {
        bail!("nothing to extract");
    }
    let prompt = format!(
        "Read the conversation below and list the facts worth keeping after it ends. \
         Keep only what stays true and useful in a later session: project conventions, \
         paths, commands that work, environment quirks, decisions and their reasons, \
         credential-free endpoints, and mistakes not to repeat.\n\n\
         Do not keep: what happened in this conversation, task state, things you are unsure \
         about, secrets or tokens, or anything the user did not confirm.\n\n\
         Reply with a JSON array of at most {MAX_CANDIDATES} objects, nothing else:\n\
         [{{\"text\": \"one sentence fact\", \"tags\": [\"short\", \"topic\"]}}]\n\
         Reply with [] when nothing qualifies.\n\n\
         <transcript>\n{transcript}\n</transcript>"
    );
    let request_messages = vec![Message::User {
        content: prompt,
        images: Vec::new(),
        timestamp: now_millis(),
    }];
    let tools = Vec::new();
    let request = ChatRequest {
        system_prompt: "You decide what is worth remembering across coding sessions. \
                        Reply with a JSON array only.",
        messages: &request_messages,
        tools: &tools,
    };
    let mut events = provider.stream(model, request).await?;
    let mut text = String::new();
    while let Some(event) = events.recv().await {
        match event {
            AssistantEvent::TextDelta { delta } => text.push_str(&delta),
            AssistantEvent::Error { message } => bail!("{message}"),
            AssistantEvent::Done { .. } => break,
            _ => {}
        }
    }
    parse_candidates(&text, source, scope)
}

/// A candidate shape as the model is asked for it.
#[derive(Debug, Deserialize)]
struct Candidate {
    text: String,
    #[serde(default)]
    tags: Vec<String>,
}

/// Parses the reply, tolerating a code fence and prose around the array.
fn parse_candidates(
    reply: &str,
    source: &str,
    scope: MemoryScope,
) -> Result<Vec<MemoryEntry>> {
    let start = reply.find('[');
    let end = reply.rfind(']');
    let (Some(start), Some(end)) = (start, end) else {
        bail!("the extractor did not return a JSON array");
    };
    if end < start {
        bail!("the extractor returned a malformed JSON array");
    }
    let candidates: Vec<Candidate> = serde_json::from_str(&reply[start..=end])
        .with_context(|| "the extractor returned an array that does not match the shape")?;
    Ok(candidates
        .into_iter()
        .filter(|candidate| !candidate.text.trim().is_empty())
        .take(MAX_CANDIDATES)
        .enumerate()
        .map(|(index, candidate)| MemoryEntry {
            id: format!("p{}-{index}", now_millis().unsigned_abs() % 1_000_000),
            text: candidate.text.trim().to_string(),
            tags: candidate.tags,
            created: now_millis(),
            source: source.to_string(),
            scope,
        })
        .collect())
}

/// Same fact twice, ignoring case, punctuation spacing and surrounding blanks.
fn same_text(left: &str, right: &str) -> bool {
    let normalize = |text: &str| {
        text.trim()
            .to_ascii_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    normalize(left) == normalize(right)
}

/// A short id that is unique in `existing`.
fn new_id(existing: &[MemoryEntry]) -> String {
    let mut salt = existing.len() as u64 + 1;
    loop {
        let id = format!("m{:06x}", (now_millis() as u64 ^ salt.rotate_left(13)) & 0xff_ffff);
        if !existing.iter().any(|entry| entry.id == id) {
            return id;
        }
        salt += 1;
    }
}

fn read_jsonl(path: &Path) -> Vec<MemoryEntry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<MemoryEntry>(line) {
            Ok(entry) => entries.push(entry),
            Err(error) => eprintln!(
                "wind-pi: warning: {}:{} is not a memory entry: {error}",
                path.display(),
                number + 1
            ),
        }
    }
    entries
}

/// Rewrites the file in place. One entry per line keeps `git diff` readable.
fn write_jsonl(path: &Path, entries: &[MemoryEntry]) -> Result<()> {
    let mut text = String::new();
    for entry in entries {
        text.push_str(&serde_json::to_string(entry)?);
        text.push('\n');
    }
    let temporary = path.with_extension("jsonl.tmp");
    std::fs::write(&temporary, text)
        .with_context(|| format!("could not write {}", temporary.display()))?;
    std::fs::rename(&temporary, path)
        .with_context(|| format!("could not replace {}", path.display()))?;
    Ok(())
}

fn write_entries(dir: &Path, entries: &[MemoryEntry]) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    write_jsonl(&dir.join("memory.jsonl"), entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (Memory, PathBuf) {
        let root = crate::test_support::temp_dir(&format!("memory-{name}"));
        let paths = MemoryPaths::new(&root, &root.join("config"));
        (Memory::load(paths), root)
    }

    fn entry(text: &str, scope: MemoryScope) -> MemoryEntry {
        MemoryEntry {
            id: "p1-0".to_string(),
            text: text.to_string(),
            tags: vec!["tag".to_string()],
            created: 0,
            source: "session:x#1".to_string(),
            scope,
        }
    }

    #[test]
    fn remembers_writes_and_reloads() {
        let (mut memory, root) = store("roundtrip");
        let written = memory
            .remember("tests need `cargo test --lib`", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        assert!(written.id.starts_with('m'));

        let reloaded = Memory::load(MemoryPaths::new(&root, &root.join("config")));
        assert_eq!(reloaded.entries().len(), 1);
        assert_eq!(reloaded.entries()[0].text, "tests need `cargo test --lib`");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_restated_fact_is_one_entry_with_merged_tags() {
        let (mut memory, root) = store("dedupe");
        memory
            .remember("Use Rust 1.92+", vec!["toolchain".to_string()], "user", MemoryScope::Project)
            .unwrap();
        memory
            .remember("use   rust 1.92+", vec!["build".to_string()], "user", MemoryScope::Project)
            .unwrap();
        assert_eq!(memory.entries().len(), 1);
        let entry = &memory.entries()[0];
        assert_eq!(entry.tags, vec!["toolchain".to_string(), "build".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scopes_are_separate_files() {
        let (mut memory, root) = store("scopes");
        memory
            .remember("project fact", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        memory
            .remember("global fact", Vec::new(), "user", MemoryScope::Global)
            .unwrap();
        assert!(root.join(".wind-pi/memory/memory.jsonl").is_file());
        assert!(root.join("config/memory/memory.jsonl").is_file());
        let reloaded = Memory::load(MemoryPaths::new(&root, &root.join("config")));
        assert_eq!(reloaded.entries().len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn candidates_are_staged_until_accepted() {
        let (mut memory, root) = store("pending");
        let added = memory
            .stage(vec![entry("the API needs a token", MemoryScope::Project)])
            .unwrap();
        assert_eq!(added, 1);
        // Staged is not remembered: it must not reach the prompt.
        assert_eq!(memory.entries().len(), 0);
        assert!(memory.prompt_section(1_000).is_none());

        let accepted = memory.accept("p1-0").unwrap().expect("candidate accepted");
        assert!(memory.pending().is_empty());
        assert_eq!(memory.entries().len(), 1);
        assert_eq!(accepted.text, "the API needs a token");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_duplicate_candidate_is_dropped() {
        let (mut memory, root) = store("dup");
        memory
            .remember("run pytest -q", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        let added = memory
            .stage(vec![
                entry("run pytest -q", MemoryScope::Project),
                entry("run pytest -q", MemoryScope::Project),
            ])
            .unwrap();
        assert_eq!(added, 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn forget_removes_from_disk() {
        let (mut memory, root) = store("forget");
        let entry = memory
            .remember("temporary", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        assert!(memory.forget(&entry.id).unwrap());
        assert!(!memory.forget(&entry.id).unwrap());
        let reloaded = Memory::load(MemoryPaths::new(&root, &root.join("config")));
        assert!(reloaded.entries().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_section_is_budgeted_and_says_when_it_is_cut() {
        let (mut memory, root) = store("budget");
        for index in 0..5 {
            memory
                .remember(
                    &format!("fact {index}"),
                    Vec::new(),
                    "user",
                    MemoryScope::Project,
                )
                .unwrap();
        }
        let full = memory.prompt_section(10_000).expect("section");
        assert!(full.contains("fact 0") && full.contains("fact 4"));
        assert!(!full.contains("more entries"));

        let tight = memory.prompt_section(200).expect("section");
        assert!(tight.contains("fact 0"));
        assert!(!tight.contains("fact 4"));
        assert!(tight.contains("more entries"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_disabled_store_writes_nothing() {
        let mut memory = Memory::disabled();
        assert!(memory.remember("x", Vec::new(), "user", MemoryScope::Project).is_err());
        assert!(memory.prompt_section(100).is_none());
        assert!(memory.is_disabled());
    }

    #[test]
    fn parses_an_array_from_fenced_prose() {
        let reply = "Here you go:\n```json\n[{\"text\":\"use cargo test\",\"tags\":[\"build\"]}]\n```";
        let candidates = parse_candidates(reply, "session:a#1", MemoryScope::Project).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].text, "use cargo test");
        assert_eq!(candidates[0].tags, vec!["build".to_string()]);
        assert_eq!(candidates[0].source, "session:a#1");
    }

    #[test]
    fn an_empty_extraction_is_not_an_error() {
        assert!(parse_candidates("[]", "user", MemoryScope::Project).unwrap().is_empty());
        assert!(parse_candidates("nothing to keep", "user", MemoryScope::Project).is_err());
    }

    #[test]
    fn a_broken_line_is_skipped_not_fatal() {
        let root = crate::test_support::temp_dir("memory-broken");
        let dir = root.join(".wind-pi").join("memory");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("memory.jsonl"),
            "{\"id\":\"m1\",\"text\":\"ok\",\"created\":1}\nnot json\n",
        )
        .unwrap();
        let memory = Memory::load(MemoryPaths::new(&root, &root.join("config")));
        assert_eq!(memory.entries().len(), 1);
        assert_eq!(memory.entries()[0].text, "ok");
        let _ = std::fs::remove_dir_all(&root);
    }
}
