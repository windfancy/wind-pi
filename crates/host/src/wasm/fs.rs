//! Generic, read-only filesystem capability.
//!
//! The host knows nothing about nuclei templates, nikto databases, or any other
//! product format. It only lists/reads files under explicit `--allow-dir` roots;
//! parsing and domain filtering stay in components.

use std::path::{Path, PathBuf};

use base64::Engine;
use serde_json::{Value, json};

use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::state::HostState;

const DEFAULT_LIMIT: usize = 200;
const MAX_LIMIT: usize = 2000;
const DEFAULT_MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 12;

impl HostState {
    pub fn op_fs_list(&mut self, value: &Value) -> Result<String, HostError> {
        let root = value
            .get("root")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|root| !root.is_empty())
            .ok_or_else(|| HostError::Invalid("missing root".into()))?;
        let root = self.resolve_read_path(root)?;
        self.check_read_root(&root)?;
        let recursive = value
            .get("recursive")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let include_hidden = value
            .get("include_hidden")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let limit = value
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_LIMIT as u64)
            .clamp(1, MAX_LIMIT as u64) as usize;
        let offset = value.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let extensions = strings(value, "extensions");
        let path_contains = value
            .get("path_contains")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        let mut files = Vec::new();
        collect(&root, recursive, include_hidden, &mut files, 0);
        files.sort();
        let mut matched = 0usize;
        let mut out = Vec::new();
        let mut truncated = false;
        for path in files {
            if !extensions.is_empty()
                && !extensions.iter().any(|ext| {
                    path.extension()
                        .and_then(|value| value.to_str())
                        .map(|value| value.eq_ignore_ascii_case(ext))
                        .unwrap_or(false)
                })
            {
                continue;
            }
            if !path_contains.is_empty()
                && !path
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains(&path_contains)
            {
                continue;
            }
            matched += 1;
            if matched <= offset {
                continue;
            }
            if out.len() >= limit {
                truncated = true;
                break;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            out.push(json!({
                "path": path.to_string_lossy(),
                "bytes": meta.len(),
                "mtime_ms": meta.modified().ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_millis() as u64)
                    .unwrap_or(0),
            }));
        }
        Ok(json!({
            "entries": out,
            "matched": matched,
            "returned": out.len(),
            "truncated": truncated,
        })
        .to_string())
    }

    pub fn op_fs_read(&mut self, value: &Value) -> Result<String, HostError> {
        let path = value
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| HostError::Invalid("missing path".into()))?;
        let path = self.resolve_read_path(path)?;
        self.check_read_root(&path)?;
        let max_bytes = value
            .get("max_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_MAX_BYTES)
            .clamp(1, MAX_FILE_BYTES);
        let force_binary = value
            .get("binary")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut bytes = std::fs::read(&path)
            .map_err(|error| HostError::Runtime(format!("read failed: {error}")))?;
        let truncated = bytes.len() as u64 > max_bytes;
        if truncated {
            bytes.truncate(max_bytes as usize);
        }
        let text = std::str::from_utf8(&bytes).ok();
        let binary = force_binary || text.is_none();
        let content = if binary {
            Value::Null
        } else {
            json!(text.unwrap_or(""))
        };
        let content_b64 = if binary {
            json!(base64::engine::general_purpose::STANDARD.encode(&bytes))
        } else {
            Value::Null
        };
        Ok(json!({
            "path": path.to_string_lossy(),
            "bytes": bytes.len(),
            "truncated": truncated,
            "binary": binary,
            "content": content,
            "content_b64": content_b64,
        })
        .to_string())
    }

    fn resolve_read_path(&self, raw: &str) -> Result<PathBuf, HostError> {
        let path = Path::new(raw);
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.scope
                .read_roots
                .first()
                .map(|root| root.join(path))
                .ok_or_else(|| {
                    HostError::Invalid(
                        "relative path requires at least one --allow-dir root".into(),
                    )
                })?
        };
        joined
            .canonicalize()
            .map_err(|error| HostError::Runtime(format!("resolve path: {error}")))
    }

    fn check_read_root(&self, path: &Path) -> Result<(), HostError> {
        let allowed = self
            .scope
            .read_roots
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| path.starts_with(root));
        if allowed {
            Ok(())
        } else {
            Err(HostError::Denied(format!(
                "{} is outside --allow-dir roots",
                path.display()
            )))
        }
    }
}

fn collect(
    dir: &Path,
    recursive: bool,
    include_hidden: bool,
    out: &mut Vec<PathBuf>,
    depth: usize,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            if recursive {
                collect(&path, recursive, include_hidden, out, depth + 1);
            }
        } else if path.is_file() {
            out.push(path);
        }
    }
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    match value.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(|item| item.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|item| !item.is_empty())
            .collect(),
        Some(Value::String(text)) => text
            .split(',')
            .map(|item| item.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|item| !item.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::Scope;
    use crate::wasm::shared::SharedHost;
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    #[test]
    fn lists_yaml_in_allowed_root() {
        let root = crate::test_support::temp_dir("fs-list");
        std::fs::write(root.join("mock.yaml"), "id: mock\n").unwrap();
        let shared = Arc::new(SharedHost::default());
        let mut state = HostState::new(
            "test".into(),
            root.clone(),
            Scope {
                read_roots: vec![root.clone()],
                ..Scope::default()
            },
            HashSet::from(["fs".to_string()]),
            HashMap::new(),
            shared,
        );
        let out = state
            .op_fs_list(&json!({
                "root": root.to_string_lossy(),
                "extensions": ["yaml"],
                "limit": 5
            }))
            .unwrap();
        let out: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(out["entries"].as_array().unwrap().len(), 1);
    }

    #[test]
    #[ignore = "requires WIND_PI_TEST_TEMPLATE_DIR"]
    fn lists_and_reads_real_templates() {
        let Ok(raw) = std::env::var("WIND_PI_TEST_TEMPLATE_DIR") else {
            return;
        };
        let root = PathBuf::from(raw);
        if !root.is_dir() {
            return;
        }
        let mut state = HostState::new(
            "test".into(),
            std::env::temp_dir(),
            Scope {
                read_roots: vec![root.clone()],
                ..Scope::default()
            },
            HashSet::from(["fs".to_string()]),
            HashMap::new(),
            Arc::new(SharedHost::default()),
        );
        let listed = state
            .op_fs_list(&json!({
                "root": root.to_string_lossy(),
                "extensions": ["yaml", "yml"],
                "limit": 3
            }))
            .unwrap();
        let listed: Value = serde_json::from_str(&listed).unwrap();
        let entries = listed["entries"].as_array().unwrap();
        assert!(!entries.is_empty());
        let path = entries[0]["path"].as_str().unwrap();
        let read = state
            .op_fs_read(&json!({"path": path, "max_bytes": 4096}))
            .unwrap();
        let read: Value = serde_json::from_str(&read).unwrap();
        assert!(read["content"].as_str().unwrap().contains("id:"));
    }
}
