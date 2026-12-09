//! Host-owned string sequences and pairs.
//!
//! Components never read files. They receive a handle and pull batches; the
//! host enforces the allowed directories and keeps the items out of the model
//! context.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::state::HostState;

const MAX_ITEMS: usize = 2_000_000;

struct WordlistEntry {
    component: String,
    kind: &'static str,
    items: Vec<String>,
    cursor: usize,
}

#[derive(Default)]
pub struct WordlistTable {
    next_id: u64,
    entries: HashMap<String, WordlistEntry>,
}

impl WordlistTable {
    fn insert(&mut self, component: &str, kind: &'static str, items: Vec<String>) -> String {
        self.next_id = self.next_id.wrapping_add(1);
        let handle = format!("w{}", self.next_id);
        self.entries.insert(
            handle.clone(),
            WordlistEntry {
                component: component.to_string(),
                kind,
                items,
                cursor: 0,
            },
        );
        handle
    }

    fn get_mut(&mut self, handle: &str, component: &str) -> Result<&mut WordlistEntry, String> {
        let entry = self
            .entries
            .get_mut(handle)
            .ok_or_else(|| format!("wordlist handle not found: {handle}"))?;
        if entry.component != component {
            return Err("wordlist handle belongs to another component".to_string());
        }
        Ok(entry)
    }
}

impl HostState {
    pub fn op_wordlist_open(&mut self, value: &Value) -> Result<String, HostError> {
        let path = value
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty());
        let words = value.get("words").and_then(Value::as_array);
        let pairs = value.get("pairs").and_then(Value::as_array);
        if path.is_some() && (words.is_some() || pairs.is_some()) {
            return Err(HostError::Invalid(
                "use either path or words/pairs, not both".into(),
            ));
        }
        if words.is_some() && pairs.is_some() {
            return Err(HostError::Invalid(
                "use either words or pairs, not both".into(),
            ));
        }

        let (kind, items) = if let Some(path) = path {
            let path = self.allowed_wordlist_path(path)?;
            let text = std::fs::read_to_string(&path)
                .map_err(|error| HostError::Runtime(format!("read wordlist: {error}")))?;
            let mut items = Vec::new();
            for line in text.lines() {
                let line = line.trim_end_matches('\r').trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                items.push(line.to_string());
                if items.len() >= MAX_ITEMS {
                    break;
                }
            }
            ("words", items)
        } else if let Some(words) = words {
            let items = string_array(words)?;
            ("words", items)
        } else if let Some(pairs) = pairs {
            let items = string_array(pairs)?;
            ("pairs", items)
        } else {
            return Err(HostError::Invalid(
                "missing path, words or pairs".into(),
            ));
        };

        let total = items.len();
        let mut table = self
            .shared
            .wordlists
            .lock()
            .map_err(|_| HostError::Runtime("wordlist table poisoned".into()))?;
        let handle = table.insert(&self.component_id, kind, items);
        Ok(json!({
            "handle": handle,
            "kind": kind,
            "total": total,
        })
        .to_string())
    }

    pub fn op_wordlist_next(&mut self, value: &Value) -> Result<String, HostError> {
        let handle = required_str(value, "handle")?;
        let count = value
            .get("n")
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .clamp(1, 1000) as usize;
        let mut table = self
            .shared
            .wordlists
            .lock()
            .map_err(|_| HostError::Runtime("wordlist table poisoned".into()))?;
        let entry = table
            .get_mut(&handle, &self.component_id)
            .map_err(HostError::Invalid)?;
        let end = (entry.cursor + count).min(entry.items.len());
        let items = entry.items[entry.cursor..end].to_vec();
        entry.cursor = end;
        let done = entry.cursor >= entry.items.len();
        Ok(json!({
            "items": items,
            "cursor": entry.cursor,
            "total": entry.items.len(),
            "kind": entry.kind,
            "done": done,
        })
        .to_string())
    }

    pub fn op_wordlist_seek(&mut self, value: &Value) -> Result<String, HostError> {
        let handle = required_str(value, "handle")?;
        let position = value
            .get("position")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let mut table = self
            .shared
            .wordlists
            .lock()
            .map_err(|_| HostError::Runtime("wordlist table poisoned".into()))?;
        let entry = table
            .get_mut(&handle, &self.component_id)
            .map_err(HostError::Invalid)?;
        entry.cursor = position.min(entry.items.len());
        Ok(json!({
            "cursor": entry.cursor,
            "total": entry.items.len(),
            "done": entry.cursor >= entry.items.len(),
        })
        .to_string())
    }

    pub fn op_wordlist_close(&mut self, value: &Value) -> Result<String, HostError> {
        let handle = required_str(value, "handle")?;
        let mut table = self
            .shared
            .wordlists
            .lock()
            .map_err(|_| HostError::Runtime("wordlist table poisoned".into()))?;
        let entry = table
            .entries
            .remove(&handle)
            .ok_or_else(|| HostError::Invalid(format!("wordlist handle not found: {handle}")))?;
        if entry.component != self.component_id {
            table.entries.insert(handle.clone(), entry);
            return Err(HostError::Invalid(
                "wordlist handle belongs to another component".into(),
            ));
        }
        Ok("{}".to_string())
    }

    fn allowed_wordlist_path(&self, path: &str) -> Result<PathBuf, HostError> {
        let candidate = Path::new(path);
        let candidate = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|error| HostError::Runtime(format!("cwd: {error}")))?
                .join(candidate)
        };
        let candidate = candidate
            .canonicalize()
            .map_err(|error| HostError::Runtime(format!("resolve wordlist path: {error}")))?;
        if !candidate.is_file() {
            return Err(HostError::Invalid("wordlist path is not a file".into()));
        }
        let mut roots: Vec<PathBuf> = self.scope.read_roots.clone();
        roots.push(self.data_dir.clone());
        if let Ok(cwd) = std::env::current_dir() {
            roots.push(cwd);
        }
        for root in roots {
            let Ok(root) = root.canonicalize() else {
                continue;
            };
            if candidate.starts_with(&root) {
                return Ok(candidate);
            }
        }
        Err(HostError::Denied(format!(
            "wordlist path {} is outside the allowed directories",
            candidate.display()
        )))
    }
}

fn required_str(value: &Value, key: &str) -> Result<String, HostError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| HostError::Invalid(format!("missing {key}")))
}

fn string_array(items: &[Value]) -> Result<Vec<String>, HostError> {
    if items.len() > MAX_ITEMS {
        return Err(HostError::Invalid(format!(
            "too many items; limit is {MAX_ITEMS}"
        )));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let text = item
            .as_str()
            .ok_or_else(|| HostError::Invalid("items must be strings".into()))?;
        if !text.is_empty() {
            out.push(text.to_string());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::shared::SharedHost;
    use crate::wasm::{Scope, state::HostState};
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    fn state(dir: &std::path::Path) -> HostState {
        HostState::new(
            "test".into(),
            dir.to_path_buf(),
            Scope::default(),
            HashSet::from(["wordlist".to_string()]),
            HashMap::new(),
            Arc::new(SharedHost::default()),
        )
    }

    #[test]
    fn pulls_words_in_batches() {
        let dir = crate::test_support::temp_dir("wordlist");
        let mut state = state(&dir);
        let opened = state
            .op_wordlist_open(&json!({ "words": ["a", "b", "c"] }))
            .unwrap();
        let handle = serde_json::from_str::<Value>(&opened).unwrap()["handle"]
            .as_str()
            .unwrap()
            .to_string();
        let first = state
            .op_wordlist_next(&json!({ "handle": handle, "n": 2 }))
            .unwrap();
        let first: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(first["items"], json!(["a", "b"]));
        assert_eq!(first["done"], json!(false));
        let second = state
            .op_wordlist_next(&json!({ "handle": handle }))
            .unwrap();
        let second: Value = serde_json::from_str(&second).unwrap();
        assert_eq!(second["items"], json!(["c"]));
        assert_eq!(second["done"], json!(true));
    }

    #[test]
    fn rejects_paths_outside_roots() {
        let dir = crate::test_support::temp_dir("wordlist-outside");
        // The allowed roots are the read roots, the component's data directory,
        // and the current directory, so "outside" has to leave the checkout.
        let outside_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the crate has a parent directory")
            .to_path_buf();
        let outside = outside_dir.join(format!("wt-outside-{}.txt", std::process::id()));
        std::fs::write(&outside, "x\n").unwrap();
        let mut state = state(&dir);
        let error = state
            .op_wordlist_open(&json!({ "path": outside.to_string_lossy() }))
            .unwrap_err();
        let _ = std::fs::remove_file(&outside);
        assert!(format!("{error:?}").contains("outside"));
    }
}
