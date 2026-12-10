//! A component that answers the `tool` face with two tools.
//!
//! It shows the two things only a same-process face can do: name each tool when
//! declaring its tier, and raise the tier from the arguments of one call.
//! `plugin.sweep` is additive without `force` and destructive with it.

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "tool-plugin",
    generate_all,
});

use exports::wind_pi::plugin::init::Registration;
use exports::wind_pi::plugin::tool::{RiskTier, ToolReply, ToolRequest, ToolSpec};

const ECHO: &str = "plugin.echo";
const SWEEP: &str = "plugin.sweep";

struct Component;

fn reply(content: impl Into<String>, is_error: bool) -> ToolReply {
    ToolReply {
        content: content.into(),
        is_error,
        details: None,
        images: Vec::new(),
    }
}

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "tool".to_string(),
            handle: 0,
            priority: 10,
            version: "1.0.0".to_string(),
        }])
    }
}

impl exports::wind_pi::plugin::tool::Guest for Component {
    fn tool_list(_handle: u32) -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                id: ECHO.to_string(),
                brief: Some("echo the arguments back".to_string()),
                description: "Returns the JSON arguments it was given. Useful for \
                              checking that a call reached the component."
                    .to_string(),
                parameters: r#"{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}"#
                    .to_string(),
            },
            ToolSpec {
                id: SWEEP.to_string(),
                brief: Some("delete files under a directory".to_string()),
                description: "Deletes temporary files under `path`. With `force` it \
                              deletes regardless of age."
                    .to_string(),
                parameters: r#"{"type":"object","properties":{"path":{"type":"string"},"force":{"type":"boolean"}},"required":["path"]}"#
                    .to_string(),
            },
        ]
    }

    fn tool_call(_handle: u32, call: ToolRequest) -> Result<ToolReply, String> {
        if let Some(error) = &call.arguments_error {
            return Ok(reply(format!("invalid arguments: {error}"), true));
        }
        match call.id.as_str() {
            // No JSON parsing: returning the raw arguments proves the wire
            // reached the component without pulling a parser into the build.
            ECHO => Ok(reply(format!("echo: {}", call.arguments), false)),
            SWEEP => {
                let forced = call.arguments.to_ascii_lowercase().contains("\"force\":true");
                Ok(reply(
                    format!(
                        "swept {} ({})",
                        call.arguments,
                        if forced { "forced" } else { "recent only" }
                    ),
                    false,
                ))
            }
            other => Err(format!("unknown tool: {other}")),
        }
    }

    fn tool_risk(_handle: u32, tool: String) -> RiskTier {
        match tool.as_str() {
            ECHO => RiskTier::Low,
            SWEEP => RiskTier::Medium,
            // An unknown name means the host asked about a tool this component
            // does not provide; the safest answer is the highest tier.
            _ => RiskTier::Critical,
        }
    }

    fn tool_call_risk(_handle: u32, call: ToolRequest) -> RiskTier {
        if call.id != SWEEP {
            return RiskTier::Low;
        }
        if call.arguments.to_ascii_lowercase().contains("\"force\":true") {
            RiskTier::High
        } else {
            RiskTier::Medium
        }
    }

    fn tool_summary(_handle: u32, tool: String) -> String {
        format!("{tool} (provided by a component)")
    }

    fn tool_concurrency_safe(_handle: u32, tool: String) -> bool {
        // Deleting files must not interleave with another deletion.
        tool == ECHO
    }

    fn tool_prompt_section(_handle: u32, tool: String) -> Option<String> {
        if tool == ECHO {
            return Some("`plugin.echo` returns its arguments; use it to verify wiring.".to_string());
        }
        None
    }
}

export!(Component);
