//! Project trust.
//!
//! A working folder can ship settings, MCP servers, WAsm components, skills,
//! and prompt templates that run with the agent's permissions. Nothing from the
//! folder is loaded until the folder is trusted, either for this run with
//! `--approve`, saved with `/trust` (or `--approve`), or persisted by an earlier
//! decision in `<agent-dir>/trust.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Saved decisions, keyed by canonical working directory.
#[derive(Debug, Default, Serialize, Deserialize)]
struct TrustFile {
    #[serde(default)]
    trusted: BTreeMap<String, bool>,
}

/// The trust store.
pub struct Trust {
    path: PathBuf,
    trusted: BTreeMap<String, bool>,
}

impl Trust {
    /// Loads the store next to the settings file; a missing file means nothing
    /// is trusted yet.
    pub fn load() -> Self {
        let path = crate::settings::Settings::default_path().with_file_name("trust.json");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let trusted = serde_json::from_str::<TrustFile>(&text)
            .map(|file| file.trusted)
            .unwrap_or_default();
        Self { path, trusted }
    }

    /// The saved decision for `cwd`, if any.
    pub fn decision(&self, cwd: &Path) -> Option<bool> {
        self.trusted.get(&key(cwd)).copied()
    }

    /// Records and saves a decision.
    pub fn set(&mut self, cwd: &Path, trusted: bool) -> Result<()> {
        self.trusted.insert(key(cwd), trusted);
        let text = serde_json::to_string_pretty(&TrustFile {
            trusted: self.trusted.clone(),
        })
        .context("could not encode the trust store")?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("could not create {}", dir.display()))?;
        }
        std::fs::write(&self.path, text)
            .with_context(|| format!("could not write {}", self.path.display()))
    }
}

/// Project-relative resources that require trust. Empty means the folder loads
/// nothing of its own.
pub fn project_resources(cwd: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for path in [
        ".wind-pi/settings.json",
        ".wind-pi/mcp.json",
        ".wind-pi/skills",
        ".wind-pi/prompt-templates",
        ".wind-pi/keybindings.json",
        ".pi-rust/settings.json",
        "Component",
        "components",
    ] {
        let path = cwd.join(path);
        if path.exists() {
            found.push(path);
        }
    }
    found
}

fn key(cwd: &Path) -> String {
    std::fs::canonicalize(cwd)
        .unwrap_or_else(|_| cwd.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_reads_decisions() {
        let dir = crate::test_support::temp_dir("trust-store");
        let mut trust = Trust {
            path: dir.join("trust.json"),
            trusted: BTreeMap::new(),
        };
        assert_eq!(trust.decision(Path::new("/work")), None);
        trust.set(Path::new("/work"), true).unwrap();
        let reopened = Trust {
            path: dir.join("trust.json"),
            trusted: serde_json::from_str::<TrustFile>(
                &std::fs::read_to_string(dir.join("trust.json")).unwrap(),
            )
            .unwrap()
            .trusted,
        };
        assert_eq!(reopened.decision(Path::new("/work")), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_project_resources() {
        let dir = crate::test_support::temp_dir("trust-resources");
        std::fs::create_dir_all(dir.join(".wind-pi")).unwrap();
        std::fs::write(dir.join(".wind-pi/settings.json"), "{}").unwrap();
        let found = project_resources(&dir);
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with(".wind-pi/settings.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
