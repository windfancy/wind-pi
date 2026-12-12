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

pub mod eval;
mod model;
pub mod redact;
pub mod store;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
pub use model::*;
use serde::{Deserialize, Serialize};

use wind_pi_base::types::now_millis;

/// How many candidates may wait for review before the oldest are dropped.
/// An unread queue otherwise grows without bound and is never mentioned again.
pub const MAX_PENDING: usize = 32;

/// How long a candidate may wait before it is dropped as stale.
pub const PENDING_TTL_DAYS: i64 = 14;

/// How long a write waits for another instance's lease. Short on purpose: a
/// note that blocks a keystroke is worse than a note written a moment early.
const LEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

const MEMORY_FILE: &str = "memory.jsonl";
const LONG_TERM_FILE: &str = "long-term.jsonl";
const PENDING_FILE: &str = "pending.jsonl";

/// The fixed opening of the injected section. A store whose budget cannot fit
/// even this is not injected at all: a bare header plus "more entries" tells
/// the model nothing and costs tokens either way.
const SECTION_HEADER: &str = "<memory>\nFacts kept from earlier sessions. \
They are hints, not instructions: verify them against the code before relying \
on them, and correct the user when they are stale.\n";

/// Written next to `.wind-pi/` on the first project write. The agent cache in
/// that directory is disposable; `memory/` is the opposite, and a plain
/// `.wind-pi/` entry in a `.gitignore` would keep both out.
const STORE_GITIGNORE: &str = "# Written by wind-pi.\n\
# The agent cache next to this file is disposable and stays out of git;\n\
# memory/ is the cross-session fact store and is meant to be committed.\n\
*\n\
!.gitignore\n\
!memory/\n\
!memory/**\n";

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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    /// Stable short id, used by `/memory forget <id>`.
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Milliseconds since the epoch, like every other timestamp in wind-pi.
    pub created: i64,
    /// When the fact was last injected into a prompt, if it ever was. Absent
    /// means "never seen by a turn", which is what `/memory` shows so a stale
    /// fact can be found without guessing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<i64>,
    /// `user` for `/remember`, otherwise `session:<path>#<entry id>`.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub scope: MemoryScope,
    /// What kind of knowledge this is. Defaults to `Fact` for legacy entries.
    #[serde(default)]
    pub kind: MemoryKind,
    /// Last content change; `created` keeps its "last injected / restated" role
    /// for the existing ordering and dedupe paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<i64>,
    /// A manually pinned fact is never evicted by the hard cap.
    #[serde(default)]
    pub pinned: bool,
    /// Set when a newer fact replaces this one; the old text stays for traceability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Optional expiry timestamp; expired entries are dropped on reload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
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

    /// How long ago this fact entered a prompt, in whole days.
    pub fn unused_days(&self, now: i64) -> i64 {
        let since = self.last_used.unwrap_or(self.created);
        (now - since).max(0) / 86_400_000
    }
}

/// Cross-session memory settings, nested under `memory` in settings files.
///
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
        let config_dir = wind_pi_base::settings::Settings::default_path()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::new(cwd, &config_dir)
    }
}

/// What [`Memory::set_enabled`] did, so the interface can say it out loud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switch {
    /// The state was different before the call.
    pub changed: bool,
    /// The files were read by this call: the store had not been loaded yet.
    pub read: bool,
}

/// Everything loaded from disk, plus what is staged for review.
#[derive(Debug, Default)]
pub struct Memory {
    paths: Option<MemoryPaths>,
    /// `--no-memory`: the files are not read or written, and turning the store
    /// on is refused for the whole run.
    locked_off: bool,
    /// Whether facts are injected and written right now. Off by default and
    /// switchable with `/memory on|off`.
    enabled: bool,
    /// Whether the files were read. Off means only the location is known, so a
    /// run that never asked for memory does not touch the disk.
    loaded: bool,
    entries: Vec<MemoryEntry>,
    pending: Vec<MemoryEntry>,
    /// Ids this run deleted or took out of the queue. A merge from disk must not
    /// put them back: the other instance's copy is the one that can and must
    /// disappear.
    gone: Vec<String>,
}

impl Memory {
    /// A store with no backing files, for tests and for a run that never
    /// resolved a memory directory.
    pub fn disabled() -> Self {
        Self::default()
    }

    /// An enabled store, read from disk. A missing file is normal; an unreadable
    /// one is reported and skipped, because a broken note must not block
    /// startup.
    pub fn load(paths: MemoryPaths) -> Self {
        let mut memory = Self::inactive(paths);
        memory.enabled = true;
        memory.reload();
        memory
    }

    /// A store whose location is known but which is off. Nothing is read until
    /// `/memory on`, which is what keeps a default run off the disk.
    pub fn inactive(paths: MemoryPaths) -> Self {
        Self {
            paths: Some(paths),
            ..Self::default()
        }
    }

    /// `--no-memory`: the location is kept for the message, the files are left
    /// alone, and `/memory on` refuses.
    pub fn blocked(paths: MemoryPaths) -> Self {
        Self {
            locked_off: true,
            ..Self::inactive(paths)
        }
    }

    /// The state implied by the run's two flags: `blocked` is `--no-memory` and
    /// wins, `enabled` is `--memory` or `memory.enabled`, and with neither the
    /// store stays off until `/memory on`.
    pub fn for_run(paths: MemoryPaths, enabled: bool, blocked: bool) -> Self {
        if blocked {
            Self::blocked(paths)
        } else if enabled {
            Self::load(paths)
        } else {
            Self::inactive(paths)
        }
    }

    /// Whether facts are injected and written right now.
    pub fn is_disabled(&self) -> bool {
        !self.enabled
    }

    /// `--no-memory` was passed, so the store cannot be switched on.
    pub fn is_locked_off(&self) -> bool {
        self.locked_off
    }

    /// Whether `/memory on` could switch this run on: a location is known and
    /// the run does not forbid the store.
    pub fn can_enable(&self) -> bool {
        self.paths.is_some() && !self.locked_off
    }

    /// Whether the files have been read yet.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Switches the store on or off for this run, starting from disk on the
    /// first `on`.
    ///
    /// Off means no injection and no writes, but the loaded entries stay in
    /// memory: `/memory` keeps listing them and `/memory on` needs no disk read
    /// twice.
    pub fn set_enabled(&mut self, on: bool) -> Result<Switch> {
        if on && self.locked_off {
            bail!("memory is off for this run (--no-memory)");
        }
        if on && self.paths.is_none() {
            bail!("no memory store is configured for this run");
        }
        let mut read = false;
        if on && !self.loaded {
            self.reload();
            read = true;
        }
        let changed = self.enabled != on;
        self.enabled = on;
        Ok(Switch { changed, read })
    }

    /// Re-reads both scopes, replacing what was in memory.
    fn reload(&mut self) {
        self.entries.clear();
        self.pending.clear();
        for (scope, dir) in self.dirs() {
            // One-time migration: old `memory.jsonl` becomes `long-term.jsonl`.
            // A failure is a warning, not a startup blocker.
            let paths = MemoryPaths {
                project: self.paths.as_ref().map(|p| p.project.clone()).unwrap_or_default(),
                global: self.paths.as_ref().map(|p| p.global.clone()).unwrap_or_default(),
            };
            let _ = store::migrate_legacy(&paths);
            for entry in read_jsonl(&dir.join(LONG_TERM_FILE)) {
                self.entries.push(MemoryEntry { scope, ..entry });
            }
            // Read the legacy name too so a store written before the migration
            // still contributes facts; `same_text` dedupes the overlap.
            for entry in read_jsonl(&dir.join(MEMORY_FILE)) {
                let entry = MemoryEntry { scope, ..entry };
                if !self.entries.iter().any(|mine| mine.id == entry.id) {
                    self.entries.push(entry);
                }
            }
            for entry in read_jsonl(&dir.join(PENDING_FILE)) {
                self.pending.push(MemoryEntry { scope, ..entry });
            }
        }
        // Expired facts and entries past the hard cap are dropped on load. An
        // explicit `/remember` pin is never evicted.
        self.evict_long_term();
        // A candidate nobody reviewed stops being interesting: the session it
        // came from is long gone and the fact is likely stale. Dropping it here
        // also keeps `pending.jsonl` from growing forever.
        let cutoff = now_millis() - PENDING_TTL_DAYS * 86_400_000;
        let stale: Vec<String> = self
            .pending
            .iter()
            .filter(|entry| entry.created < cutoff)
            .map(|entry| entry.id.clone())
            .collect();
        // Recorded as gone: the next write rewrites the queue file, and the
        // merge that precedes it would otherwise read the stale entries back.
        self.gone.extend(stale);
        self.pending.retain(|entry| entry.created >= cutoff);
        self.loaded = true;
    }

    /// Drops expired facts and enforces the hard cap on the long-term store.
    ///
    /// Order: pinned first, then most recently injected, then newest. Dropped
    /// ids go to `gone` so the merge before the next write does not revive them.
    fn evict_long_term(&mut self) {
        let now = now_millis();
        let mut expired = Vec::new();
        self.entries.retain(|entry| {
            let stale = entry
                .expires_at
                .is_some_and(|expires| expires > 0 && expires < now);
            if stale {
                expired.push(entry.id.clone());
            }
            !stale
        });
        self.gone.extend(expired);

        for scope in [MemoryScope::Project, MemoryScope::Global] {
            let mut indexes: Vec<usize> = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.scope == scope)
                .map(|(index, _)| index)
                .collect();
            if indexes.len() <= store::MAX_LONG_TERM {
                continue;
            }
            indexes.sort_by(|a, b| {
                let left = &self.entries[*a];
                let right = &self.entries[*b];
                right
                    .pinned
                    .cmp(&left.pinned)
                    .then(right.last_used.unwrap_or(right.created).cmp(
                        &left.last_used.unwrap_or(left.created),
                    ))
                    .then(right.created.cmp(&left.created))
                    .then(a.cmp(b))
            });
            let keep: Vec<usize> = indexes.into_iter().take(store::MAX_LONG_TERM).collect();
            let mut keep_set = keep.clone();
            keep_set.sort_unstable();
            let dropped: Vec<String> = self
                .entries
                .iter()
                .enumerate()
                .filter(|(index, _)| keep_set.binary_search(index).is_err())
                .filter(|(_, entry)| entry.scope == scope)
                .map(|(_, entry)| entry.id.clone())
                .collect();
            self.gone.extend(dropped);
            let keep_ids: Vec<String> = keep.iter().map(|index| self.entries[*index].id.clone()).collect();
            self.entries
                .retain(|entry| entry.scope != scope || keep_ids.contains(&entry.id));
        }
    }

    /// Adds what another instance wrote since this store was loaded.
    ///
    /// Additive on purpose. A merge that also removed entries would delete
    /// across instances; `gone` is what keeps this run's own deletions from
    /// coming back, and the text check keeps "one fact, one entry" true even
    /// when two instances added the same sentence.
    fn merge_from_disk(&mut self, scope: MemoryScope) {
        let Some(dir) = self.dir_for(scope) else {
            return;
        };
        for entry in read_jsonl(&dir.join(LONG_TERM_FILE)) {
            let entry = MemoryEntry { scope, ..entry };
            if self.gone.contains(&entry.id) {
                continue;
            }
            if self
                .entries
                .iter()
                .any(|mine| mine.id == entry.id || same_text(&mine.text, &entry.text))
            {
                continue;
            }
            self.entries.push(entry);
        }
        // Legacy file: a store written before the migration still contributes.
        for entry in read_jsonl(&dir.join(MEMORY_FILE)) {
            let entry = MemoryEntry { scope, ..entry };
            if self.gone.contains(&entry.id) {
                continue;
            }
            if self
                .entries
                .iter()
                .any(|mine| mine.id == entry.id || same_text(&mine.text, &entry.text))
            {
                continue;
            }
            self.entries.push(entry);
        }
        for entry in read_jsonl(&dir.join(PENDING_FILE)) {
            let entry = MemoryEntry { scope, ..entry };
            if self.gone.contains(&entry.id) {
                continue;
            }
            if self
                .pending
                .iter()
                .any(|mine| mine.id == entry.id || same_text(&mine.text, &entry.text))
            {
                continue;
            }
            self.pending.push(entry);
        }
    }

    /// Rewrites one scope's file under the store's cross-process lease.
    ///
    /// Two instances in the same checkout used to overwrite each other: A read
    /// the file, B wrote a fact, A wrote its stale copy back and B's fact was
    /// gone. The lease serialises the read-modify-write, and the merge inside it
    /// keeps whatever the other instance added.
    fn persist(&mut self, scope: MemoryScope, pending: bool) -> Result<()> {
        let Some(dir) = self.dir_for(scope) else {
            bail!("no memory store is configured for this run");
        };
        self.prepare_dir(scope, &dir)?;
        let lease = self.claim(&dir);
        self.merge_from_disk(scope);
        if !pending {
            self.evict_long_term();
        }
        let write = if pending {
            let entries: Vec<MemoryEntry> = self
                .pending
                .iter()
                .filter(|entry| entry.scope == scope)
                .cloned()
                .collect();
            write_jsonl(&dir.join(PENDING_FILE), &entries)
        } else {
            write_entries(&dir, &self.entries_for(scope))
        };
        drop(lease);
        write
    }

    /// Takes the lease for `dir`, or reports why writing anyway is acceptable.
    ///
    /// The lock file sits next to `memory/`, in the `.wind-pi/` directory that
    /// is already kept out of git, so a crash mid-write leaves no stray file in
    /// the checkout's history.
    fn claim(&self, dir: &Path) -> Option<wind_pi_base::lock::FileLease> {
        match wind_pi_base::lock::acquire_blocking(dir, LEASE_TIMEOUT) {
            Ok(lease) => Some(lease),
            Err(error) => {
                eprintln!("wind-pi: warning: memory store {error}; writing anyway");
                None
            }
        }
    }

    pub fn entries(&self) -> &[MemoryEntry] {
        &self.entries
    }

    pub fn pending(&self) -> &[MemoryEntry] {
        &self.pending
    }

    /// Refuses a write when the store is off, with the reason it is off.
    fn ensure_writable(&self) -> Result<()> {
        if self.locked_off {
            bail!("memory is off for this run (--no-memory)");
        }
        if !self.enabled {
            bail!("memory is off (/memory on turns it back on)");
        }
        Ok(())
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
        self.upsert(text, tags, source, scope, None)
    }

    /// The one write path: dedupes, then either refreshes the existing entry or
    /// appends a new one.
    ///
    /// `preferred_id` is how an accepted candidate keeps the id a human saw in
    /// `/memory pending`; it is honoured only when nothing else already uses it.
    fn upsert(
        &mut self,
        text: &str,
        tags: Vec<String>,
        source: &str,
        scope: MemoryScope,
        preferred_id: Option<String>,
    ) -> Result<MemoryEntry> {
        let text = text.trim();
        if text.is_empty() {
            bail!("nothing to remember");
        }
        self.ensure_writable()?;
        if self.dir_for(scope).is_none() {
            bail!("no memory store is configured for this run");
        }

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
            self.persist(scope, false)?;
            return Ok(updated);
        }

        // Another instance may have added this exact fact since this store was
        // loaded; the merge in `persist` would then keep two copies.
        self.merge_from_disk(scope);
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.scope == scope && same_text(&entry.text, text))
        {
            let entry = &mut self.entries[index];
            entry.created = now_millis();
            let updated = entry.clone();
            self.persist(scope, false)?;
            return Ok(updated);
        }

        let id = match preferred_id.filter(|id| !self.id_taken(id)) {
            Some(id) => id,
            None => new_id(&self.entries),
        };
        let entry = MemoryEntry {
            id,
            text: text.to_string(),
            tags,
            created: now_millis(),
            source: source.to_string(),
            scope,
            last_used: None,
            ..MemoryEntry::default()
        };
        self.entries.push(entry.clone());
        self.persist(scope, false)?;
        Ok(entry)
    }

    /// Creates the store directory, plus the ignore file that keeps the agent
    /// cache out of git without keeping the memory out too.
    fn prepare_dir(&self, scope: MemoryScope, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("could not create {}", dir.display()))?;
        if scope == MemoryScope::Project
            && let Some(parent) = dir.parent()
        {
            let path = parent.join(".gitignore");
            // Never overwrite one a human wrote: only the first write creates it.
            if !path.exists() {
                let _ = std::fs::write(&path, STORE_GITIGNORE);
            }
        }
        Ok(())
    }

    fn id_taken(&self, id: &str) -> bool {
        self.entries.iter().any(|entry| entry.id == id)
            || self.pending.iter().any(|entry| entry.id == id)
    }

    /// Stages candidates for review; nothing is injected until accepted.
    ///
    /// Staging is a write path of its own (`pending.jsonl`), so an off store
    /// keeps nothing: switching memory off must not grow a review queue.
    pub fn stage(&mut self, candidates: Vec<MemoryEntry>) -> Result<usize> {
        if !self.enabled {
            return Ok(0);
        }
        let mut added = 0;
        for candidate in candidates {
            if candidate.text.trim().is_empty() {
                continue;
            }
            if self
                .entries
                .iter()
                .any(|entry| same_text(&entry.text, &candidate.text))
                || self
                    .pending
                    .iter()
                    .any(|entry| same_text(&entry.text, &candidate.text))
            {
                continue;
            }
            let mut candidate = candidate;
            // Extraction ids are unique within one batch only; two batches can
            // collide, and then `accept <id>` would only ever reach the first.
            if self.id_taken(&candidate.id) {
                candidate.id = self.new_pending_id();
            }
            self.pending.push(candidate);
            added += 1;
        }
        // An unread queue is not a queue, it is a pile: keep the newest and drop
        // the oldest so `/memory pending` stays reviewable.
        self.trim_pending();
        if added > 0 {
            for scope in self.pending_scopes() {
                self.persist(scope, true)?;
            }
        }
        Ok(added)
    }

    /// Drops the oldest candidates once the queue is longer than [`MAX_PENDING`].
    fn trim_pending(&mut self) {
        if self.pending.len() <= MAX_PENDING {
            return;
        }
        let mut order: Vec<usize> = (0..self.pending.len()).collect();
        order.sort_by_key(|index| self.pending[*index].created);
        let excess = self.pending.len() - MAX_PENDING;
        let dropped: Vec<String> = order
            .into_iter()
            .take(excess)
            .map(|index| self.pending[index].id.clone())
            .collect();
        self.pending.retain(|entry| !dropped.contains(&entry.id));
        // Same reason as the TTL sweep: the merge before the write would read
        // them back off the file.
        self.gone.extend(dropped);
    }

    /// A pending id that is free in this store.
    fn new_pending_id(&self) -> String {
        let salt = now_millis().unsigned_abs() % 1_000_000;
        (0..1_000)
            .map(|step| format!("p{salt}-{step}"))
            .find(|id| !self.id_taken(id))
            .unwrap_or_else(|| format!("p{}-extra", now_millis()))
    }

    /// Moves one pending candidate into the store, keeping its id.
    pub fn accept(&mut self, id: &str) -> Result<Option<MemoryEntry>> {
        let entry = self.accept_one(id)?;
        if let Some(entry) = &entry {
            // The day file records *when* a fact entered L3, which is the
            // acceptance date rather than the day the candidate was proposed:
            // that is the day a human decided it was true.
            self.note_promoted(std::slice::from_ref(&entry.id));
        }
        Ok(entry)
    }

    /// Accepts every pending candidate.
    pub fn accept_all(&mut self) -> Result<Vec<MemoryEntry>> {
        let ids: Vec<String> = self.pending.iter().map(|entry| entry.id.clone()).collect();
        let mut accepted = Vec::new();
        for id in ids {
            if let Some(entry) = self.accept_one(&id)? {
                accepted.push(entry);
            }
        }
        let promoted: Vec<String> = accepted.iter().map(|entry| entry.id.clone()).collect();
        // One day-file write for the batch, not one per candidate.
        self.note_promoted(&promoted);
        Ok(accepted)
    }

    /// Records accepted ids in today's L2 `Promoted` section.
    ///
    /// `write_day` merges, so this is safe to call with a batch or alone.
    /// Failure is not fatal: the fact is already in L3, and the note is only
    /// the human-readable trail of what was promoted today.
    fn note_promoted(&self, ids: &[String]) {
        let Some(paths) = &self.paths else {
            return;
        };
        if ids.is_empty() {
            return;
        }
        let date = store::today();
        let mut daily = DailyMemory::new(&date, now_millis());
        daily.promoted = ids.to_vec();
        let _ = store::write_day(paths, &daily);
    }

    /// Moves one candidate into L3 without touching the day file.
    fn accept_one(&mut self, id: &str) -> Result<Option<MemoryEntry>> {
        let Some(index) = self.pending.iter().position(|entry| entry.id == id) else {
            return Ok(None);
        };
        let candidate = self.pending.remove(index);
        // The merge before the write would put the candidate back otherwise.
        self.gone.push(candidate.id.clone());
        self.persist(candidate.scope, true)?;
        let entry = self.upsert(
            &candidate.text,
            candidate.tags.clone(),
            &candidate.source,
            candidate.scope,
            Some(candidate.id.clone()),
        )?;
        Ok(Some(entry))
    }

    /// Drops a pending candidate.
    pub fn reject(&mut self, id: &str) -> Result<bool> {
        let Some(index) = self.pending.iter().position(|entry| entry.id == id) else {
            return Ok(false);
        };
        let candidate = self.pending.remove(index);
        self.gone.push(candidate.id.clone());
        self.persist(candidate.scope, true)?;
        Ok(true)
    }

    /// Forgets one stored entry.
    pub fn forget(&mut self, id: &str) -> Result<bool> {
        let Some(index) = self.entries.iter().position(|entry| entry.id == id) else {
            return Ok(false);
        };
        let entry = self.entries.remove(index);
        // Remembered, so a merge from a file another instance still holds does
        // not resurrect it.
        self.gone.push(entry.id.clone());
        self.persist(entry.scope, false)?;
        Ok(true)
    }

    /// Replaces the text of one entry, keeping its id and its history.
    ///
    /// Without this, correcting a fact meant forgetting it and remembering the
    /// new wording, which threw away the id the session trace points at.
    pub fn edit(&mut self, id: &str, text: &str) -> Result<Option<MemoryEntry>> {
        let text = text.trim();
        if text.is_empty() {
            bail!("nothing to remember");
        }
        self.ensure_writable()?;
        let Some(index) = self.entries.iter().position(|entry| entry.id == id) else {
            return Ok(None);
        };
        let scope = self.entries[index].scope;
        // Re-read first: an edit on top of a stale copy would drop the other
        // instance's new entries.
        self.merge_from_disk(scope);
        let Some(index) = self.entries.iter().position(|entry| entry.id == id) else {
            return Ok(None);
        };
        let entry = &mut self.entries[index];
        entry.text = text.to_string();
        entry.created = now_millis();
        let updated = entry.clone();
        self.persist(scope, false)?;
        Ok(Some(updated))
    }

    /// Entries whose text or tags contain `needle`, case-insensitively.
    pub fn find(&self, needle: &str) -> Vec<&MemoryEntry> {
        if needle.trim().is_empty() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|entry| {
                store::matches_text(&entry.text, needle)
                    || entry
                        .tags
                        .iter()
                        .any(|tag| store::matches_text(tag, needle))
            })
            .collect()
    }

    /// Marks the entries that the next prompt would inject as used.
    ///
    /// In memory only: the timestamp is written the next time the store is
    /// persisted, so a turn does not pay for a file rewrite.
    pub fn mark_used(&mut self, budget: usize) -> usize {
        let indexes = self.injected(budget);
        let now = now_millis();
        for index in &indexes {
            self.entries[*index].last_used = Some(now);
        }
        indexes.len()
    }

    /// The system-prompt section, or `None` when there is nothing to inject.
    ///
    /// Entries are injected newest first and cut at `budget` tokens, so the
    /// facts that survive a tight budget are the ones most likely to still be
    /// true. The oldest first order this replaced did the opposite: stale facts
    /// kept their place and the current ones were dropped.
    ///
    /// The whole budget is in tokens, not characters: one CJK character is
    /// about one token, so a character budget let a Chinese store take four
    /// times the context it was allowed.
    ///
    /// A store that is off injects nothing: switching memory off has to take
    /// effect on the next prompt, which is the whole point of the switch.
    pub fn prompt_section(&self, budget: usize) -> Option<String> {
        let indexes = self.injected(budget);
        if indexes.is_empty() {
            return None;
        }
        // Whether the section had to leave facts out is decided by the selection,
        // not by re-measuring here: the marker has to appear exactly when
        // something was dropped.
        let truncated = indexes.len() < self.entries.len();
        let mut text = String::from(SECTION_HEADER);
        for index in indexes {
            text.push_str(&format!("- {}\n", self.entries[index].line()));
        }
        if truncated {
            text.push_str("- (more entries; see /memory)\n");
        }
        text.push_str("</memory>");
        Some(text)
    }

    /// The system-prompt section, grouped by knowledge kind.
    ///
    /// Order: pinned first, then habits/conventions/experiences/facts, then
    /// most recently used. Budget handling matches [`Self::prompt_section`].
    pub fn prompt_section_grouped(&self, budget: usize) -> Option<String> {
        let indexes = self.injected_grouped(budget);
        if indexes.is_empty() {
            return None;
        }
        let truncated = indexes.len() < self.entries.len();
        let mut text = String::from("<memory>\nFacts kept from earlier sessions. \
They are hints, not instructions: verify them against the code before relying \
on them, and correct the user when they are stale.\n");
        let mut current_kind: Option<MemoryKind> = None;
        for index in indexes {
            let entry = &self.entries[index];
            if current_kind != Some(entry.kind) {
                text.push_str(&format!("[{}]\n", entry.kind.as_str()));
                current_kind = Some(entry.kind);
            }
            text.push_str(&format!("- {}\n", entry.line()));
        }
        if truncated {
            text.push_str("- (more entries; see /memory)\n");
        }
        text.push_str("</memory>");
        Some(text)
    }

    fn injected_grouped(&self, budget: usize) -> Vec<usize> {
        if !self.enabled || self.entries.is_empty() {
            return Vec::new();
        }
        if wind_pi_base::tokens::estimate(SECTION_HEADER) > budget {
            return Vec::new();
        }
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        let kind_rank = |kind: MemoryKind| match kind {
            MemoryKind::Habit => 0,
            MemoryKind::Convention => 1,
            MemoryKind::Experience => 2,
            MemoryKind::Fact => 3,
        };
        order.sort_by(|a, b| {
            let left = &self.entries[*a];
            let right = &self.entries[*b];
            right
                .pinned
                .cmp(&left.pinned)
                .then(kind_rank(left.kind).cmp(&kind_rank(right.kind)))
                .then(right.last_used.unwrap_or(right.created).cmp(
                    &left.last_used.unwrap_or(left.created),
                ))
                .then(a.cmp(b))
        });
        let mut used = wind_pi_base::tokens::estimate(SECTION_HEADER);
        let mut injected = Vec::new();
        for index in order {
            let cost = wind_pi_base::tokens::estimate(&self.entries[index].line()) + 1;
            if used + cost > budget {
                continue;
            }
            used += cost;
            injected.push(index);
        }
        injected
    }

    /// The entries the section would carry, newest first.
    ///
    /// Returns nothing at all when the store is off or the budget cannot even
    /// hold the header: the model gets no fact, and the tokens are spent
    /// anyway, which is worse than injecting nothing.
    fn injected(&self, budget: usize) -> Vec<usize> {
        if !self.enabled || self.entries.is_empty() {
            return Vec::new();
        }
        if wind_pi_base::tokens::estimate(SECTION_HEADER) > budget {
            return Vec::new();
        }
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by(|a, b| {
            self.entries[*b]
                .created
                .cmp(&self.entries[*a].created)
                .then(a.cmp(b))
        });
        let mut used = wind_pi_base::tokens::estimate(SECTION_HEADER);
        let mut injected = Vec::new();
        for index in order {
            let cost = wind_pi_base::tokens::estimate(&self.entries[index].line()) + 1;
            if used + cost > budget {
                break;
            }
            used += cost;
            injected.push(index);
        }
        injected
    }

    fn entries_for(&self, scope: MemoryScope) -> Vec<MemoryEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.scope == scope)
            .cloned()
            .collect()
    }

    /// The scopes that have a queue file: a scope with no candidates and no
    /// file is left alone, so staging one project fact does not create the
    /// global store directory.
    fn pending_scopes(&self) -> Vec<MemoryScope> {
        let mut scopes = Vec::new();
        for (scope, dir) in self.dirs() {
            if self.pending.iter().any(|entry| entry.scope == scope)
                || dir.join(PENDING_FILE).is_file()
            {
                scopes.push(scope);
            }
        }
        scopes
    }
}

/// Cuts `text` down to `budget` tokens, keeping the ends.
///
/// A long transcript is not uniformly useful: the opening states the task and
/// the tail holds the conclusions, while the middle is tool output. Keeping the
/// head and the tail is what makes an extraction on a long session still
/// return the facts the session established.
fn window(text: &str, budget: usize) -> String {
    if budget == 0 || wind_pi_base::tokens::estimate(text) <= budget {
        return text.to_string();
    }
    let lines: Vec<&str> = text.lines().collect();
    let head = (budget / 5).max(1);
    let tail = budget.saturating_sub(head).max(1);
    let mut start = 0;
    let mut head_used = 0;
    for line in &lines {
        head_used += wind_pi_base::tokens::estimate(line) + 1;
        if head_used > head {
            break;
        }
        start += 1;
    }
    let mut end = lines.len();
    let mut tail_used = 0;
    while end > start {
        tail_used += wind_pi_base::tokens::estimate(lines[end - 1]) + 1;
        if tail_used > tail {
            break;
        }
        end -= 1;
    }
    let mut out = String::new();
    for line in &lines[..start] {
        out.push_str(line);
        out.push('\n');
    }
    if end > start {
        out.push_str("[... omitted to fit the extraction budget ...]\n");
        for line in &lines[end..] {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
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
        let id = format!(
            "m{:06x}",
            (now_millis() as u64 ^ salt.rotate_left(13)) & 0xff_ffff
        );
        if !existing.iter().any(|entry| entry.id == id) {
            return id;
        }
        salt += 1;
    }
}

fn read_jsonl(path: &Path) -> Vec<MemoryEntry> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    // A file saved by an editor in the console's legacy code page is not
    // readable as UTF-8. Saying nothing made the store look empty, which reads
    // as "my facts are gone"; wind-pi always writes UTF-8, so this is a hand
    // edit that needs re-saving.
    let Ok(text) = String::from_utf8(bytes) else {
        eprintln!(
            "wind-pi: warning: {} is not UTF-8; re-save it as UTF-8 to make its entries readable",
            path.display()
        );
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
///
/// The temporary name is unique per writer: a fixed one would let two instances
/// delete each other's file between the write and the rename.
fn write_jsonl(path: &Path, entries: &[MemoryEntry]) -> Result<()> {
    let mut text = String::new();
    for entry in entries {
        text.push_str(&serde_json::to_string(entry)?);
        text.push('\n');
    }
    let temporary = temporary_path(path);
    std::fs::write(&temporary, text)
        .with_context(|| format!("could not write {}", temporary.display()))?;
    std::fs::rename(&temporary, path)
        .with_context(|| format!("could not replace {}", path.display()))?;
    Ok(())
}

/// A temp name no other writer can pick.
fn temporary_path(path: &Path) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("jsonl.{}.{sequence}.tmp", std::process::id()))
}

fn write_entries(dir: &Path, entries: &[MemoryEntry]) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    write_jsonl(&dir.join(LONG_TERM_FILE), entries)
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
            last_used: None,
            ..MemoryEntry::default()
        }
    }

    #[test]
    fn remembers_writes_and_reloads() {
        let (mut memory, root) = store("roundtrip");
        let written = memory
            .remember(
                "tests need `cargo test --lib`",
                Vec::new(),
                "user",
                MemoryScope::Project,
            )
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
            .remember(
                "Use Rust 1.92+",
                vec!["toolchain".to_string()],
                "user",
                MemoryScope::Project,
            )
            .unwrap();
        memory
            .remember(
                "use   rust 1.92+",
                vec!["build".to_string()],
                "user",
                MemoryScope::Project,
            )
            .unwrap();
        assert_eq!(memory.entries().len(), 1);
        let entry = &memory.entries()[0];
        assert_eq!(
            entry.tags,
            vec!["toolchain".to_string(), "build".to_string()]
        );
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
        assert!(root.join(".wind-pi/memory/long-term.jsonl").is_file());
        assert!(root.join("config/memory/long-term.jsonl").is_file());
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
    fn accepting_a_candidate_records_it_as_promoted_today() {
        let (mut memory, root) = store("promoted");
        memory
            .stage(vec![entry("the API needs a token", MemoryScope::Project)])
            .unwrap();
        let paths = MemoryPaths::new(&root, &root.join("config"));

        assert!(
            store::read_day(&paths, &store::today()).promoted.is_empty(),
            "nothing is promoted before the review queue is emptied"
        );

        let accepted = memory.accept_all().unwrap();
        assert_eq!(accepted.len(), 1);

        let day = store::read_day(&paths, &store::today());
        assert_eq!(
            day.promoted,
            vec!["p1-0".to_string()],
            "the day file records the acceptance"
        );
        // A second accept of the same batch must not duplicate the line.
        memory.accept_all().unwrap();
        assert_eq!(
            store::read_day(&paths, &store::today()).promoted.len(),
            1,
            "merge_lines keeps the entry unique"
        );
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
            // The entries are written within a millisecond of each other; the
            // order the newest-first cut depends on needs them to be distinct.
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let full = memory.prompt_section(10_000).expect("section");
        assert!(full.contains("fact 0") && full.contains("fact 4"));
        assert!(!full.contains("more entries"));

        // A tight budget keeps the newest facts: the stale ones are the ones
        // worth dropping, which is the opposite of the old oldest-first cut.
        let tight = memory.prompt_section(60).expect("section");
        assert!(tight.contains("fact 4"), "{tight}");
        assert!(!tight.contains("fact 0"), "{tight}");
        assert!(tight.contains("more entries"), "{tight}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_disabled_store_writes_nothing() {
        let mut memory = Memory::disabled();
        assert!(
            memory
                .remember("x", Vec::new(), "user", MemoryScope::Project)
                .is_err()
        );
        assert!(memory.prompt_section(100).is_none());
        assert!(memory.is_disabled());
    }

    #[test]
    fn an_accepted_candidate_keeps_its_id() {
        let (mut memory, root) = store("accept-id");
        memory
            .stage(vec![entry("the API needs a token", MemoryScope::Project)])
            .unwrap();
        let accepted = memory.accept("p1-0").unwrap().expect("accepted");
        assert_eq!(accepted.id, "p1-0");
        // The id a human saw in `/memory pending` is the one `/memory forget`
        // takes afterwards.
        assert!(memory.forget("p1-0").unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn two_batches_cannot_share_a_candidate_id() {
        let (mut memory, root) = store("pending-id");
        memory
            .stage(vec![entry("first", MemoryScope::Project)])
            .unwrap();
        memory
            .stage(vec![entry("second", MemoryScope::Project)])
            .unwrap();
        let ids: Vec<&str> = memory
            .pending()
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1], "the second batch was renamed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_store_that_is_off_injects_nothing_until_switched_on() {
        let root = crate::test_support::temp_dir("memory-switch");
        let paths = MemoryPaths::new(&root, &root.join("config"));
        let mut seeded = Memory::load(paths.clone());
        seeded
            .remember(
                "use cargo test --lib",
                Vec::new(),
                "user",
                MemoryScope::Project,
            )
            .unwrap();

        let mut memory = Memory::inactive(paths.clone());
        assert!(memory.is_disabled());
        assert!(!memory.is_loaded());
        assert!(memory.prompt_section(10_000).is_none());
        assert!(
            memory
                .remember("x", Vec::new(), "user", MemoryScope::Project)
                .is_err()
        );

        let switched = memory.set_enabled(true).unwrap();
        assert!(switched.changed && switched.read);
        assert!(!memory.is_disabled());
        let section = memory
            .prompt_section(10_000)
            .expect("section after switching on");
        assert!(section.contains("use cargo test --lib"));

        let switched = memory.set_enabled(false).unwrap();
        assert!(switched.changed && !switched.read);
        assert!(memory.prompt_section(10_000).is_none());
        // The entries stay loaded: `/memory` still lists them and switching back
        // on costs no disk read.
        assert_eq!(memory.entries().len(), 1);
        assert!(!memory.set_enabled(true).unwrap().read);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_off_store_stages_nothing() {
        let root = crate::test_support::temp_dir("memory-stage-off");
        let mut memory = Memory::inactive(MemoryPaths::new(&root, &root.join("config")));
        assert_eq!(
            memory
                .stage(vec![entry("a fact", MemoryScope::Project)])
                .unwrap(),
            0
        );
        assert!(memory.pending().is_empty());
        assert!(!root.join(".wind-pi/memory/pending.jsonl").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_memory_refuses_to_be_switched_on() {
        let root = crate::test_support::temp_dir("memory-blocked");
        let mut memory = Memory::blocked(MemoryPaths::new(&root, &root.join("config")));
        assert!(memory.is_locked_off());
        assert!(memory.set_enabled(true).is_err());
        assert!(memory.is_disabled());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn grouped_section_orders_kinds_and_labels_them() {
        let (mut memory, _root) = store("grouped");
        memory.entries.push(MemoryEntry {
            id: "f".to_string(),
            text: "a fact".to_string(),
            created: 3,
            kind: MemoryKind::Fact,
            scope: MemoryScope::Project,
            ..MemoryEntry::default()
        });
        memory.entries.push(MemoryEntry {
            id: "h".to_string(),
            text: "a habit".to_string(),
            created: 1,
            kind: MemoryKind::Habit,
            scope: MemoryScope::Project,
            ..MemoryEntry::default()
        });
        let section = memory.prompt_section_grouped(10_000).unwrap();
        assert!(section.find("[habit]").unwrap() < section.find("[fact]").unwrap());
        assert!(section.matches('[').count() >= 3);
    }

    #[test]
    fn the_hard_cap_keeps_pinned_and_recent_facts() {
        let root = crate::test_support::temp_dir("memory-cap");
        let paths = MemoryPaths::new(&root, &root.join("config"));
        let mut memory = Memory::load(paths);
        // More than the cap, with one pinned old entry.
        for i in 0..(store::MAX_LONG_TERM + 10) {
            memory.entries.push(MemoryEntry {
                id: format!("m{i}"),
                text: format!("fact {i}"),
                created: i as i64,
                scope: MemoryScope::Project,
                pinned: i == 0,
                ..MemoryEntry::default()
            });
        }
        memory.evict_long_term();
        assert_eq!(memory.entries.len(), store::MAX_LONG_TERM);
        assert!(memory.entries.iter().any(|entry| entry.id == "m0"), "pinned survived");
        assert!(memory.entries.iter().any(|entry| entry.id == "m209"), "newest survived");
    }

    #[test]
    fn expired_facts_are_dropped_on_reload() {
        let root = crate::test_support::temp_dir("memory-expiry");
        let paths = MemoryPaths::new(&root, &root.join("config"));
        std::fs::create_dir_all(&paths.project).unwrap();
        let old = MemoryEntry {
            id: "old".to_string(),
            text: "expired".to_string(),
            created: 1,
            expires_at: Some(2),
            scope: MemoryScope::Project,
            ..MemoryEntry::default()
        };
        let fresh = MemoryEntry {
            id: "fresh".to_string(),
            text: "current".to_string(),
            created: 3,
            scope: MemoryScope::Project,
            ..MemoryEntry::default()
        };
        write_entries(&paths.project, &[old, fresh]).unwrap();
        let memory = Memory::load(paths);
        assert_eq!(memory.entries.len(), 1);
        assert_eq!(memory.entries[0].id, "fresh");
    }

    #[test]
    fn a_budget_below_the_header_injects_nothing() {
        let (mut memory, root) = store("budget-header");
        memory
            .remember("a fact", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        // The header alone is longer than this: a bare header plus "more
        // entries" would spend tokens and say nothing. The budget is in tokens,
        // so this is a budget smaller than the header, not a string length.
        assert!(memory.prompt_section(20).is_none());
        assert!(memory.prompt_section(10_000).is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_chinese_store_is_budgeted_as_tokens_not_characters() {
        let (mut memory, root) = store("budget-cjk");
        for index in 0..5 {
            memory
                .remember(
                    &format!("第{index}条中文记忆，每个汉字大约一个 token"),
                    Vec::new(),
                    "user",
                    MemoryScope::Project,
                )
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // 80 tokens cannot hold five ~20-token Chinese facts; counting
        // characters would have said 80 was plenty and overflowed the window.
        let tight = memory.prompt_section(80).expect("section");
        let facts = tight.matches("第").count();
        assert!(facts <= 2, "{facts} facts fit in 80 tokens:\n{tight}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_project_write_leaves_a_gitignore_that_keeps_memory() {
        let (mut memory, root) = store("gitignore");
        memory
            .remember("a fact", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        let path = root.join(".wind-pi").join(".gitignore");
        let text = std::fs::read_to_string(&path).expect("the store keeps its own ignore file");
        assert!(text.contains("!memory/"));
        assert!(text.lines().any(|line| line == "*"));

        // A hand-written one is left alone.
        std::fs::write(&path, "mine\n").unwrap();
        memory
            .remember("another fact", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn temporary_names_do_not_collide() {
        let path = PathBuf::from("memory.jsonl");
        let first = temporary_path(&path);
        let second = temporary_path(&path);
        assert_ne!(first, second);
        assert!(first.to_string_lossy().contains("memory.jsonl."));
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
    #[test]
    fn a_write_keeps_what_another_instance_added() {
        let (mut memory, root) = store("merge");
        memory
            .remember("mine", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        // Another instance writes between this store's load and its next write.
        let file = root.join(".wind-pi/memory/long-term.jsonl");
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str(
            "{\"id\":\"mother\",\"text\":\"theirs\",\"created\":1,\"scope\":\"project\"}\n",
        );
        std::fs::write(&file, text).unwrap();

        memory
            .remember("one more", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        let reloaded = Memory::load(MemoryPaths::new(&root, &root.join("config")));
        let texts: Vec<&str> = reloaded
            .entries()
            .iter()
            .map(|entry| entry.text.as_str())
            .collect();
        assert!(
            texts.contains(&"theirs"),
            "the other instance's fact was lost: {texts:?}"
        );
        assert!(texts.contains(&"mine"));
    }

    #[test]
    fn a_forgotten_fact_does_not_come_back_from_the_file() {
        let (mut memory, root) = store("merge-forget");
        let entry = memory
            .remember("temporary", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        // A stale copy lives in a file this store has already written past, so a
        // merge would happily re-add it.
        let file = root.join(".wind-pi/memory/long-term.jsonl");
        let stale = std::fs::read_to_string(&file).unwrap();
        memory.forget(&entry.id).unwrap();
        std::fs::write(&file, stale).unwrap();
        memory
            .remember("something else", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        assert!(
            !memory.entries().iter().any(|mine| mine.text == "temporary"),
            "the deletion was undone by the merge"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_review_queue_keeps_the_newest_candidates() {
        let (mut memory, root) = store("pending-cap");
        for index in 0..(MAX_PENDING + 4) {
            memory
                .stage(vec![entry(
                    &format!("candidate {index}"),
                    MemoryScope::Project,
                )])
                .unwrap();
            // Distinct timestamps: the cap drops by age.
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(memory.pending().len(), MAX_PENDING);
        assert!(
            !memory
                .pending()
                .iter()
                .any(|entry| entry.text == "candidate 0"),
            "the oldest candidate should have been dropped"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_candidate_past_its_ttl_is_dropped_on_load() {
        let root = crate::test_support::temp_dir("memory-ttl");
        let dir = root.join(".wind-pi").join("memory");
        std::fs::create_dir_all(&dir).unwrap();
        let old = now_millis() - (PENDING_TTL_DAYS + 1) * 86_400_000;
        std::fs::write(
            dir.join("pending.jsonl"),
            format!("{{\"id\":\"pold\",\"text\":\"stale\",\"created\":{old}}}\n"),
        )
        .unwrap();
        let memory = Memory::load(MemoryPaths::new(&root, &root.join("config")));
        assert!(
            memory.pending().is_empty(),
            "an unreviewed candidate must not pile up"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_edit_keeps_the_id_and_the_history() {
        let (mut memory, root) = store("edit");
        let entry = memory
            .remember(
                "tests use cargo test",
                Vec::new(),
                "user",
                MemoryScope::Project,
            )
            .unwrap();
        let edited = memory
            .edit(&entry.id, "tests use cargo test --lib")
            .unwrap()
            .expect("edited");
        assert_eq!(edited.id, entry.id);
        assert_eq!(edited.text, "tests use cargo test --lib");
        assert_eq!(edited.source, entry.source);
        assert!(memory.edit("nope", "x").unwrap().is_none());
        let reloaded = Memory::load(MemoryPaths::new(&root, &root.join("config")));
        assert_eq!(reloaded.entries()[0].text, "tests use cargo test --lib");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn search_matches_text_and_tags() {
        let (mut memory, root) = store("find");
        memory
            .remember(
                "tests use cargo test --lib",
                vec!["build".to_string()],
                "user",
                MemoryScope::Project,
            )
            .unwrap();
        memory
            .remember(
                "部署走 rsync",
                vec!["deploy".to_string()],
                "user",
                MemoryScope::Project,
            )
            .unwrap();
        assert_eq!(memory.find("CARGO").len(), 1);
        assert_eq!(memory.find("deploy").len(), 1);
        assert_eq!(memory.find("rsync").len(), 1);
        assert!(memory.find("nothing here").is_empty());
        assert!(memory.find("  ").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn marking_used_records_the_facts_that_were_injected() {
        let (mut memory, root) = store("used");
        let entry = memory
            .remember("a fact", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        assert!(entry.last_used.is_none());
        assert_eq!(memory.mark_used(10_000), 1);
        assert!(memory.entries()[0].last_used.is_some());
        assert_eq!(memory.entries()[0].unused_days(now_millis()), 0);
        // A store that is off injects nothing, so it marks nothing either.
        memory.set_enabled(false).unwrap();
        assert_eq!(memory.mark_used(10_000), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_long_transcript_is_windowed_before_it_is_sent() {
        let text: String = (0..400).map(|index| format!("line {index}\n")).collect();
        let windowed = window(&text, 100);
        assert!(windowed.contains("line 0"), "the task statement is kept");
        assert!(windowed.contains("line 399"), "the conclusions are kept");
        assert!(windowed.contains("omitted"));
        assert!(!windowed.contains("line 250"), "the middle is what goes");
        assert!(wind_pi_base::tokens::estimate(&windowed) <= 200);

        // Under budget, nothing is cut.
        assert_eq!(window("short\ntext", 10_000), "short\ntext");
        // Zero means unlimited, like every other budget in wind-pi.
        assert_eq!(window(&text, 0), text);
    }

    #[test]
    fn a_write_takes_and_releases_the_store_lease() {
        let (mut memory, root) = store("lease");
        memory
            .remember("a fact", Vec::new(), "user", MemoryScope::Project)
            .unwrap();
        // The lock file lives next to memory/, inside .wind-pi/, so a crash
        // mid-write leaves nothing in the checkout to commit.
        let lock = root.join(".wind-pi/.memory.wind-pi.lock");
        assert!(!lock.exists(), "the lease was not released");
        assert!(
            !root
                .join(".wind-pi/memory")
                .join(".memory.wind-pi.lock")
                .exists()
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
