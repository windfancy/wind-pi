//! A component that answers the `compactor` face.
//!
//! Summarizing normally asks a model; here the policy is data-only so the
//! sample stays offline: it reports how much was dropped and keeps the tail.
//! A real plugin would call `host.call` to reach a model instead.

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "compactor-plugin",
    generate_all,
});

use exports::wind_pi::plugin::compactor::CompactRequest;
use exports::wind_pi::plugin::init::Registration;

struct Component;

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "compactor".to_string(),
            handle: 0,
            priority: 10,
            version: "1.0.0".to_string(),
        }])
    }
}

impl exports::wind_pi::plugin::compactor::Guest for Component {
    fn compactor_summarize(_handle: u32, request: CompactRequest) -> Result<String, String> {
        if request.summary.trim().is_empty() {
            return Err("nothing to summarize".to_string());
        }
        let lines = request.summary.lines().count();
        let tail: Vec<&str> = request
            .summary
            .lines()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        Ok(format!(
            "compacted {lines} line(s); the last three were:\n{}",
            tail.join("\n")
        ))
    }

    /// Drops everything but the tail, like the host does, so a plugin and the
    /// built-in agree on what "keep recent" means.
    fn compactor_retain(_handle: u32, messages: Vec<String>, keep_recent: u64) -> Vec<String> {
        let keep = keep_recent as usize;
        if keep == 0 || messages.len() <= keep {
            return messages;
        }
        messages[messages.len() - keep..].to_vec()
    }
}

export!(Component);
