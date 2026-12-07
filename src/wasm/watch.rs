//! Watching the component directories so a changed component is picked up
//! without a restart.
//!
//! Off by default (`--watch-components`): it costs a notification thread and a
//! rescan per change, and most runs never touch the component directory. The
//! watcher only reports *that* something settled — deciding what changed is the
//! reload's job, because `notify` reports editor churn (a `write` plus a
//! `rename`) as several events for one logical change.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use notify::{RecursiveMode, Watcher};

/// How long to keep swallowing events after the first one, so one editor save
/// (which is several filesystem events) produces one reload.
const QUIET_AFTER: Duration = Duration::from_millis(400);

/// Watches the directories components load from.
pub struct ComponentWatcher {
    // Dropping the watcher stops the thread it owns, so it is kept alive here.
    _watcher: notify::RecommendedWatcher,
    changes: Receiver<()>,
    dirs: Vec<PathBuf>,
}

impl ComponentWatcher {
    /// Starts watching `dirs`. A directory that does not exist yet is watched
    /// through its parent, so creating `components/` later still counts.
    pub fn start(dirs: &[PathBuf]) -> Result<Self> {
        let (tx, changes) = channel();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            // Any event may mean "the directory changed shape": editors write
            // beside the target and rename, so filtering by kind misses saves.
            if event.is_ok() {
                let _ = tx.send(());
            }
        })
        .context("could not start the component watcher")?;

        let mut watched = Vec::new();
        for dir in dirs {
            let target = if dir.is_dir() {
                dir.clone()
            } else {
                // Watch the parent so creating the directory itself is seen.
                let Some(parent) = dir.parent() else {
                    continue;
                };
                if !parent.is_dir() {
                    continue;
                }
                parent.to_path_buf()
            };
            if watched.contains(&target) {
                continue;
            }
            watcher
                .watch(&target, RecursiveMode::Recursive)
                .with_context(|| format!("could not watch {}", target.display()))?;
            watched.push(target);
        }

        Ok(Self {
            _watcher: watcher,
            changes,
            dirs: watched,
        })
    }

    /// The directories this watcher ended up covering, for a notice.
    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// Blocks until a change settles. Returns false on timeout.
    pub fn wait(&self, timeout: Duration) -> bool {
        match self.changes.recv_timeout(timeout) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => return false,
        }
        let deadline = Instant::now() + QUIET_AFTER;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            if self.changes.recv_timeout(remaining).is_err() {
                break;
            }
        }
        true
    }
}

/// What a rescan wants the registry to do, computed as a pure value so the
/// diff can be tested without touching the filesystem.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReloadPlan {
    /// Names to drop: they existed and no longer do.
    pub removed: Vec<String>,
    /// Names to (re)install: new, or existing with a changed component.
    pub replaced: Vec<String>,
}

impl ReloadPlan {
    pub fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.replaced.is_empty()
    }

    /// One line for the interface, or `None` when the scan found nothing.
    ///
    /// Every tool in the new scan is reinstalled (an upgrade keeps its name),
    /// so the line counts rather than lists them.
    pub fn summary(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut parts = vec![format!("{} tool(s) reloaded", self.replaced.len())];
        if !self.removed.is_empty() {
            parts.push(format!("removed {}", self.removed.join(", ")));
        }
        Some(parts.join("; "))
    }
}

/// Compares the tool names before and after a rescan.
///
/// A component upgrade keeps the name, so "still present" is not "unchanged":
/// the caller passes the new tool set, and every name in it is reinstalled.
pub fn plan_reload(previous: &[String], next: &[String]) -> ReloadPlan {
    let next_set: std::collections::HashSet<&str> =
        next.iter().map(String::as_str).collect();
    ReloadPlan {
        removed: previous
            .iter()
            .filter(|name| !next_set.contains(name.as_str()))
            .cloned()
            .collect(),
        // Every name in the new set is (re)installed: an upgrade keeps the
        // name but changes the code, so "still present" is not "unchanged".
        replaced: next.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn an_unchanged_directory_reloads_nothing_new() {
        let plan = plan_reload(&names(&["a", "b"]), &names(&["a", "b"]));
        assert!(plan.removed.is_empty());
        assert_eq!(plan.replaced, names(&["a", "b"]));
        assert!(plan.summary().is_some());
    }

    #[test]
    fn a_removed_component_is_dropped() {
        let plan = plan_reload(&names(&["a", "b"]), &names(&["a"]));
        assert_eq!(plan.removed, names(&["b"]));
        assert_eq!(plan.replaced, names(&["a"]));
        assert_eq!(plan.summary().unwrap(), "1 tool(s) reloaded; removed b");
    }

    #[test]
    fn a_new_component_is_installed() {
        let plan = plan_reload(&names(&["a"]), &names(&["a", "c"]));
        assert!(plan.removed.is_empty());
        assert_eq!(plan.replaced, names(&["a", "c"]));
    }

    #[test]
    fn an_empty_scan_removes_everything_it_saw_before() {
        let plan = plan_reload(&names(&["a", "b"]), &[]);
        assert_eq!(plan.removed, names(&["a", "b"]));
        assert!(plan.replaced.is_empty());
    }
}
