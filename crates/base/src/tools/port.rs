//! The built-in `tool` face: one `Tool` behind the `tool` port.
//!
//! The registry stores `Tool` implementations; every call, risk decision and
//! piece of metadata goes through this adapter, so a built-in, a WASM component
//! and an MCP tool take the same call site.

use std::sync::Arc;

use serde_json::Value;

use crate::risk::RiskLevel;
use crate::tools::{Tool, ToolContext, ToolOutput, ToolRiskFuture};
use wind_pi_kern::ports::tool::{
    ImageData, RiskFuture, RiskTier, ToolCall, ToolFuture, ToolPort, ToolReply, ToolSpec,
};

/// Wraps one `Tool` as a `tool` face.
pub struct BuiltinTool {
    tool: Arc<dyn Tool>,
    /// The run context, when the adapter is used for a call. A plugin never
    /// receives host objects, so the port signature stays context-free and the
    /// context is injected here instead.
    context: Option<ToolContext>,
}

impl BuiltinTool {
    /// Metadata-only adapter (list / risk / summary / prompt section).
    pub fn metadata(tool: Arc<dyn Tool>) -> Self {
        Self {
            tool,
            context: None,
        }
    }

    /// Call adapter: the context is cloned so the call can outlive the lookup.
    pub fn with_context(tool: Arc<dyn Tool>, context: &ToolContext) -> Self {
        Self {
            tool,
            context: Some(context.clone()),
        }
    }
}

impl ToolPort for BuiltinTool {
    fn list(&self) -> Vec<ToolSpec> {
        let spec = self.tool.spec();
        vec![ToolSpec {
            id: spec.name,
            brief: spec.brief,
            description: spec.description,
            parameters: spec.parameters.to_string(),
        }]
    }

    fn call<'a>(&'a self, call: &'a ToolCall) -> ToolFuture<'a> {
        Box::pin(async move {
            if let Some(error) = &call.arguments_error {
                return Ok(ToolReply::error(format!(
                    "invalid arguments for the {} tool: {error}",
                    self.tool.name()
                )));
            }
            let arguments: Value = match serde_json::from_str(&call.arguments) {
                Ok(value @ Value::Object(_)) => value,
                Ok(_) => {
                    return Ok(ToolReply::error(
                        "tool call arguments must be a JSON object",
                    ));
                }
                Err(error) => {
                    return Ok(ToolReply::error(format!(
                        "tool call arguments are not valid JSON ({error}): {}",
                        call.arguments
                    )));
                }
            };
            let Some(context) = self.context.as_ref() else {
                return Err("the tool was called without a run context".to_string());
            };
            match self.tool.execute(&arguments, context).await {
                Ok(output) => Ok(to_reply(output)),
                Err(error) => Ok(ToolReply::error(format!("{error:#}"))),
            }
        })
    }

    fn risk(&self, _tool: &str) -> RiskTier {
        // One `Tool` behind one port: the name is redundant here.
        to_tier(self.tool.risk())
    }

    fn call_risk<'a>(&'a self, call: &'a ToolCall) -> RiskFuture<'a> {
        Box::pin(async move {
            let arguments = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
            to_tier(self.tool.call_risk(&arguments).await)
        })
    }

    fn summary(&self, _tool: &str) -> String {
        self.tool.summary()
    }

    fn concurrency_safe(&self, _tool: &str) -> bool {
        self.tool.concurrency_safe()
    }

    fn prompt_section(&self, _tool: &str) -> Option<String> {
        self.tool.prompt_section()
    }
}

/// Maps the root risk level to the port tier.
pub fn to_tier(level: RiskLevel) -> RiskTier {
    match level {
        RiskLevel::None => RiskTier::None,
        RiskLevel::Low => RiskTier::Low,
        RiskLevel::Medium => RiskTier::Medium,
        RiskLevel::High => RiskTier::High,
        RiskLevel::Critical => RiskTier::Critical,
    }
}

/// Maps a port tier back to the root risk level.
pub fn to_level(tier: RiskTier) -> RiskLevel {
    match tier {
        RiskTier::None => RiskLevel::None,
        RiskTier::Low => RiskLevel::Low,
        RiskTier::Medium => RiskLevel::Medium,
        RiskTier::High => RiskLevel::High,
        RiskTier::Critical => RiskLevel::Critical,
    }
}

/// Converts a tool output to the port reply (details and images included).
fn to_reply(output: crate::tools::ToolOutput) -> ToolReply {
    ToolReply {
        content: output.text,
        is_error: output.is_error,
        details: output.details.as_ref().map(Value::to_string),
        images: output
            .images
            .into_iter()
            .map(|image| ImageData {
                mime: image.mime_type,
                data: image.data,
            })
            .collect(),
    }
}

/// Converts a port reply back to the output the interface renders.
pub fn to_output(reply: ToolReply) -> crate::tools::ToolOutput {
    crate::tools::ToolOutput {
        text: reply.content,
        is_error: reply.is_error,
        details: reply
            .details
            .as_deref()
            .and_then(|details| serde_json::from_str(details).ok()),
        images: reply
            .images
            .into_iter()
            .map(|image| crate::types::Image {
                data: image.data,
                mime_type: image.mime,
            })
            .collect(),
    }
}

/// Converts a port tool declaration to the request's tool spec.
pub fn to_ai_spec(listed: ToolSpec) -> crate::types::ToolSpec {
    crate::types::ToolSpec {
        name: listed.id,
        brief: listed.brief,
        description: listed.description,
        parameters: serde_json::from_str(&listed.parameters)
            .unwrap_or_else(|_| serde_json::json!({ "type": "object" })),
    }
}

/// Wraps one tool a component advertises as a registry `Tool`.
///
/// The gate, approval panel and prompt builder all speak the `Tool` trait, so
/// this is the only place a component's tool enters them. Risk levels pass
/// through untouched: the component declares the tier, the host still decides
/// whether to ask.
pub struct PortTool {
    port: Arc<dyn ToolPort>,
    // The registry speaks the root crate's spec, not the port's wire shape.
    spec: crate::types::ToolSpec,
}

impl PortTool {
    pub fn new(port: Arc<dyn ToolPort>, spec: crate::types::ToolSpec) -> Self {
        Self { port, spec }
    }

    /// Every tool one component advertises, each sharing the instance.
    pub fn all(port: Arc<dyn ToolPort>) -> Vec<Self> {
        port.list()
            .into_iter()
            .map(|listed| {
                let spec = crate::types::ToolSpec {
                    name: listed.id,
                    brief: listed.brief,
                    description: listed.description,
                    parameters: serde_json::from_str(&listed.parameters)
                        .unwrap_or_else(|_| serde_json::json!({ "type": "object" })),
                };
                Self::new(port.clone(), spec)
            })
            .collect()
    }
}

impl Tool for PortTool {
    fn name(&self) -> &str {
        &self.spec.name
    }

    fn spec(&self) -> crate::types::ToolSpec {
        self.spec.clone()
    }

    fn concurrency_safe(&self) -> bool {
        self.port.concurrency_safe(&self.spec.name)
    }

    fn prompt_section(&self) -> Option<String> {
        self.port.prompt_section(&self.spec.name)
    }

    fn risk(&self) -> RiskLevel {
        to_level(self.port.risk(&self.spec.name))
    }

    fn call_risk<'a>(&'a self, arguments: &'a Value) -> ToolRiskFuture<'a> {
        Box::pin(async move {
            let call = ToolCall {
                id: self.spec.name.clone(),
                arguments: arguments.to_string(),
                arguments_error: None,
            };
            to_level(self.port.call_risk(&call).await)
        })
    }

    fn summary(&self) -> String {
        self.port.summary(&self.spec.name)
    }

    fn execute<'a>(
        &'a self,
        arguments: &'a Value,
        _context: &'a ToolContext,
    ) -> crate::tools::ToolFuture<'a> {
        Box::pin(async move {
            let call = ToolCall {
                id: self.spec.name.clone(),
                arguments: arguments.to_string(),
                arguments_error: None,
            };
            let reply = self.port.call(&call).await.map_err(anyhow::Error::msg)?;
            Ok(ToolOutput {
                text: reply.content,
                is_error: reply.is_error,
                details: reply
                    .details
                    .and_then(|text| serde_json::from_str(&text).ok()),
                images: reply
                    .images
                    .into_iter()
                    .map(|image| crate::types::Image {
                        data: image.data,
                        mime_type: image.mime,
                    })
                    .collect(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiers_round_trip() {
        for level in [
            RiskLevel::None,
            RiskLevel::Low,
            RiskLevel::Medium,
            RiskLevel::High,
            RiskLevel::Critical,
        ] {
            assert_eq!(to_level(to_tier(level)), level);
        }
    }

    #[test]
    fn output_and_reply_keep_details_and_images() {
        let output = crate::tools::ToolOutput {
            text: "done".to_string(),
            is_error: false,
            details: Some(serde_json::json!({ "replacements": 2 })),
            images: vec![crate::types::Image {
                data: "aGVsbG8=".to_string(),
                mime_type: "image/png".to_string(),
            }],
        };
        let reply = to_reply(output);
        assert_eq!(reply.details.as_deref(), Some(r#"{"replacements":2}"#));
        assert_eq!(reply.images[0].mime, "image/png");
        let output = to_output(reply);
        assert_eq!(output.details.unwrap()["replacements"], 2);
        assert_eq!(output.images[0].data, "aGVsbG8=");
    }
}
