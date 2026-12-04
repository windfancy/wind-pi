//! Host state for one wasm component instance.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use serde_json::Value;
use wasmtime::component::ResourceTable;
use wasmtime::{StoreLimits, StoreLimitsBuilder};

use crate::wasm::bindings::wt::windtoolkit::wt::host::{Host, Level};
use crate::wasm::bindings::wt::windtoolkit::wt::types::HostError;
use crate::wasm::scope::Scope;

/// Timer resource used by `wasi:clocks` + `wasi:io/poll`.
pub struct Pollable {
    pub deadline: Instant,
}

impl Pollable {
    pub fn ready(&self) -> bool {
        Instant::now() >= self.deadline
    }

    pub fn remaining(&self) -> std::time::Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

// Resource stubs. Compute components and the network tools never read stdio.
pub struct WasiError;
pub struct InputStream;
pub struct OutputStream;
pub struct TerminalInput;
pub struct TerminalOutput;

pub struct HostState {
    pub table: ResourceTable,
    pub limits: StoreLimits,
    pub data_dir: PathBuf,
    pub monotonic_start: Instant,
    pub scope: Scope,
    pub capabilities: HashSet<String>,
    pub tool_capabilities: HashMap<String, HashSet<String>>,
    pub current_tool: Option<String>,
    pub component_id: String,
    pub sessions: HashMap<String, crate::wasm::http::Session>,
}

impl HostState {
    pub fn new(
        component_id: String,
        data_dir: PathBuf,
        scope: Scope,
        capabilities: HashSet<String>,
        tool_capabilities: HashMap<String, HashSet<String>>,
    ) -> Self {
        Self {
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                // wt.cve parses a ~100 MB JSON index; give it room.
                .memory_size(2048 * 1024 * 1024)
                .build(),
            data_dir,
            monotonic_start: Instant::now(),
            scope,
            capabilities,
            tool_capabilities,
            current_tool: None,
            component_id,
            sessions: HashMap::new(),
        }
    }

    fn require(&self, capability: &str) -> Result<(), HostError> {
        let capabilities = match &self.current_tool {
            Some(tool) => self.tool_capabilities.get(tool),
            None => Some(&self.capabilities),
        };
        if capabilities.is_some_and(|set| set.contains(capability)) {
            Ok(())
        } else {
            Err(HostError::Denied(format!(
                "tool {} did not declare {capability}",
                self.current_tool.as_deref().unwrap_or("<none>")
            )))
        }
    }

    fn audit(&self, event: &str, payload: Value) {
        let line = serde_json::json!({
            "ts": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            "component": self.component_id,
            "event": event,
            "payload": payload,
        })
        .to_string();
        use std::io::Write;
        let path = self.data_dir.join("audit.jsonl");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    pub fn check_url(&self, url: &str) -> Result<url::Url, HostError> {
        let parsed =
            url::Url::parse(url).map_err(|error| HostError::Invalid(format!("invalid URL: {error}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(HostError::Invalid("only http/https URLs are allowed".into()));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| HostError::Invalid("URL has no host".into()))?;
        if !self.scope.allows(host) {
            return Err(HostError::Denied(format!(
                "target {host} is not in the authorized scope; use --allow-host or --allow-any"
            )));
        }
        Ok(parsed)
    }

    pub fn check_host(&self, host: &str) -> Result<(), HostError> {
        if self.scope.allows(host) {
            Ok(())
        } else {
            Err(HostError::Denied(format!(
                "target {host} is not in the authorized scope; use --allow-host or --allow-any"
            )))
        }
    }
}

impl crate::wasm::bindings::wt::windtoolkit::wt::types::Host for HostState {}

impl Host for HostState {
    fn log(&mut self, level: Level, message: String) {
        let tag = match level {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        };
        eprintln!("[wasm:{tag}] {message}");
    }

    fn call(&mut self, method: String, payload: String) -> Result<String, HostError> {
        if let Some(capability) = capability_for(&method) {
            self.require(capability)?;
        } else {
            return Err(HostError::Denied(format!("unknown host method: {method}")));
        }
        let value: Value = serde_json::from_str(&payload)
            .map_err(|error| HostError::Invalid(format!("payload is not JSON: {error}")))?;
        self.audit(
            "host.call",
            serde_json::json!({ "method": method, "tool": self.current_tool }),
        );
        match method.as_str() {
            "http" => self.op_http(&value),
            "http_batch" => self.op_http_batch(&value),
            "session_open" => self.op_session_open(&value),
            "session_request" => self.op_session_request(&value),
            "session_form" => self.op_session_form(&value),
            "session_cookies" => self.op_session_cookies(&value),
            "session_close" => self.op_session_close(&value),
            "tcp" => self.op_tcp(&value),
            "tcp_batch" => self.op_tcp_batch(&value),
            "udp" => self.op_udp(&value),
            "dns" => self.op_dns(&value),
            "tls_cert" => self.op_tls_cert(&value),
            "sysinfo" => self.op_sysinfo(&value),
            "kb_search" => self.op_kb_search(&value),
            "raw_store" => self.op_raw_store(&value),
            "raw_stat" => self.op_raw_stat(&value),
            "kv_get" => self.op_kv_get(&value),
            "kv_put" => self.op_kv_put(&value),
            "audit" => {
                self.audit(
                    value.get("event").and_then(Value::as_str).unwrap_or("component"),
                    value.get("payload").cloned().unwrap_or(Value::Null),
                );
                Ok("{}".to_string())
            }
            _ => Err(HostError::Denied(format!("unknown host method: {method}"))),
        }
    }
}

fn capability_for(method: &str) -> Option<&'static str> {
    match method {
        "http" | "http_batch" => Some("http"),
        "session_open" | "session_request" | "session_form" | "session_cookies"
        | "session_close" => Some("session"),
        "tcp" | "tcp_batch" => Some("tcp"),
        "udp" => Some("udp"),
        "dns" => Some("dns"),
        "tls_cert" => Some("tls"),
        "sysinfo" => Some("sysinfo"),
        "kb_search" => Some("kb"),
        "raw_store" | "raw_stat" => Some("store"),
        "kv_get" | "kv_put" => Some("kv"),
        "audit" => Some("audit"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_tool_capabilities_override_component_union() {
        let mut state = HostState::new(
            "test".into(),
            std::path::PathBuf::from("."),
            Scope::default(),
            HashSet::from(["http".to_string(), "tcp".to_string()]),
            HashMap::from([(
                "tool.a".to_string(),
                HashSet::from(["tcp".to_string()]),
            )]),
        );
        state.current_tool = Some("tool.a".to_string());
        assert!(state.require("tcp").is_ok());
        assert!(state.require("http").is_err());
        state.current_tool = Some("unknown".to_string());
        assert!(state.require("tcp").is_err());
    }

    #[test]
    fn capability_mapping() {
        assert_eq!(capability_for("http"), Some("http"));
        assert_eq!(capability_for("session_form"), Some("session"));
        assert_eq!(capability_for("raw_store"), Some("store"));
        assert_eq!(capability_for("nope"), None);
    }
}
