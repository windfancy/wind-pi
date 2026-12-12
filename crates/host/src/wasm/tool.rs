//! `Tool` adapter for one tool exported by a wasm component.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use serde_json::Value;

use crate::wasm::RiskLevel;
use crate::wasm::runtime::{CallReply, WasmComponent};
use wind_pi_base::tools::{Tool, ToolContext, ToolOutput};
use wind_pi_base::types::ToolSpec;

/// Maps a component tool id (`scan.web-banner`) to a provider-safe name
/// (`scan_web_banner`). OpenAI/Anthropic-style function names do not accept
/// dots, so the mapping is mandatory, not cosmetic.
pub fn provider_name(id: &str) -> String {
    let mut out: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        out.push_str("wasm_tool");
    } else if !out.as_bytes()[0].is_ascii_alphabetic() && out.as_bytes()[0] != b'_' {
        out.insert(0, 'w');
    }
    out.truncate(64);
    out
}

pub struct WasmTool {
    name: String,
    tool_id: String,
    spec: ToolSpec,
    risk: RiskLevel,
    /// The component's own answer to "may this run next to other tools?".
    concurrency_safe: bool,
    component: Arc<WasmComponent>,
}

impl WasmTool {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: String,
        tool_id: String,
        brief: String,
        description: String,
        schema: String,
        risk: RiskLevel,
        concurrency_safe: bool,
        component: Arc<WasmComponent>,
    ) -> Self {
        let parameters = serde_json::from_str::<Value>(&schema)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| serde_json::json!({ "type": "object" }));
        let brief = brief.trim();
        Self {
            name: name.clone(),
            tool_id,
            spec: ToolSpec {
                name,
                brief: (!brief.is_empty()).then(|| brief.to_string()),
                description,
                parameters,
            },
            risk,
            concurrency_safe,
            component,
        }
    }

    /// The tier this call runs at: the static tier, raised by the component's
    /// parameter-level answer.
    ///
    /// The contract makes `risk-for` mandatory before an approval decision,
    /// because the static tier only describes the tool: `scan.sqlmap` with
    /// shell execution is not the same action as a boolean probe. The call
    /// runs on a blocking thread like `call` does, since it takes a pool
    /// instance; a failing component keeps its static tier instead of making
    /// every call of that tool fail.
    async fn dynamic_risk(&self, arguments: &Value) -> RiskLevel {
        let component = self.component.clone();
        let tool_id = self.tool_id.clone();
        let args = arguments.to_string();
        let answered =
            tokio::task::spawn_blocking(move || component.risk_for(&tool_id, &args)).await;
        match answered {
            Ok(Ok(risk)) => risk.max(self.risk),
            Ok(Err(error)) => {
                eprintln!(
                    "wind-pi: warning: {}: risk-for failed, using {}: {error:#}",
                    self.name,
                    self.risk.as_str()
                );
                self.risk
            }
            Err(error) => {
                eprintln!(
                    "wind-pi: warning: {}: risk-for task failed, using {}: {error}",
                    self.name,
                    self.risk.as_str()
                );
                self.risk
            }
        }
    }
}

impl Tool for WasmTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn concurrency_safe(&self) -> bool {
        self.concurrency_safe
    }

    fn prompt_section(&self) -> Option<String> {
        self.component.prompt_section.clone()
    }

    fn risk(&self) -> RiskLevel {
        self.risk
    }

    /// The component's argument-level answer, which may raise the static tier:
    /// `scan.sqlmap` with shell execution is not the same action as a plain
    /// probe, and the host cannot tell them apart without asking.
    fn call_risk<'a>(&'a self, arguments: &'a Value) -> wind_pi_base::tools::ToolRiskFuture<'a> {
        Box::pin(async move { self.dynamic_risk(arguments).await })
    }

    fn summary(&self) -> String {
        self.spec
            .description
            .lines()
            .next()
            .unwrap_or(self.spec.description.as_str())
            .to_string()
    }

    fn execute<'a>(
        &'a self,
        arguments: &'a Value,
        _context: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput>> + Send + 'a>> {
        Box::pin(async move {
            // The risk decision is made by the registry's gate before this
            // runs, so a component call never approves itself.
            let component = self.component.clone();
            let tool_id = self.tool_id.clone();
            let args = arguments.to_string();
            let reply = tokio::task::spawn_blocking(move || component.call(&tool_id, &args))
                .await
                .map_err(|error| anyhow::anyhow!("wasm call task failed: {error}"))??;
            Ok(into_output(reply))
        })
    }
}

fn into_output(reply: CallReply) -> ToolOutput {
    let details = reply
        .detail
        .map(|detail| serde_json::json!({ "detail": detail, "duration_ms": reply.duration_ms }));
    if reply.ok {
        let mut output = ToolOutput::ok(reply.summary);
        output.details = details;
        output
    } else {
        let mut output = ToolOutput::error(reply.summary);
        output.details = details;
        output
    }
}

#[cfg(test)]
mod tests {
    use super::provider_name;

    #[test]
    fn maps_component_ids_to_provider_safe_names() {
        assert_eq!(provider_name("scan.web-banner"), "scan_web_banner");
        assert_eq!(provider_name("hash.identify"), "hash_identify");
        assert_eq!(
            provider_name("payload.reverse-shell"),
            "payload_reverse_shell"
        );
        assert_eq!(provider_name("a/b c"), "a_b_c");
        assert_eq!(provider_name(""), "wasm_tool");
        assert_eq!(provider_name("9tool"), "w9tool");
    }
}
