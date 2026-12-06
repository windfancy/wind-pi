//! `Tool` adapter for one tool exported by a wasm component.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use serde_json::Value;

use crate::ai::types::ToolSpec;
use crate::tools::{Grants, Tool, ToolContext, ToolOutput};
use crate::wasm::RiskLevel;
use crate::wasm::runtime::{CallReply, WasmComponent};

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
    allow_risk: RiskLevel,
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
        allow_risk: RiskLevel,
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
            allow_risk,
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

/// The highest risk a call may run at without a fresh approval: the configured
/// limit, raised by anything the user granted for this session.
///
/// A tool the user allowed explicitly runs at any level, so a repeated call is
/// not asked again; a raised ceiling covers every tool up to that level.
fn permitted_rank(tool: &str, allow: RiskLevel, grants: &Grants) -> u8 {
    if grants.allows_tool(tool) {
        return RiskLevel::Critical.rank();
    }
    let raised = grants
        .ceiling()
        .and_then(|text| RiskLevel::parse(&text))
        .map(RiskLevel::rank)
        .unwrap_or(0);
    allow.rank().max(raised)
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

    fn execute<'a>(
        &'a self,
        arguments: &'a Value,
        context: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Result<ToolOutput>> + Send + 'a>> {
        Box::pin(async move {
            let risk = self.dynamic_risk(arguments).await;
            if risk.rank() > permitted_rank(&self.name, self.allow_risk, context.grants()) {
                let summary = format!(
                    "{}\nargs: {}",
                    self.spec
                        .description
                        .lines()
                        .next()
                        .unwrap_or(self.spec.description.as_str()),
                    truncate(&arguments.to_string(), 300)
                );
                let Some(approval) = context.approval() else {
                    // Non-interactive modes have no panel: say so, instead of
                    // reporting a denial the user never made.
                    return Ok(ToolOutput::error(format!(
                        "tool {} has risk {} and this run has no approval panel; \
                         pass --allow-risk {} or higher to enable it",
                        self.name,
                        risk.as_str(),
                        risk.as_str()
                    ))
                    .with_details(serde_json::json!({
                        "needs_approval": true,
                        "needed_risk": risk.as_str(),
                        "approval_channel": false,
                    })));
                };
                let decision = approval
                    .request(
                        self.name.clone(),
                        risk.as_str().to_string(),
                        summary,
                        context.cancel(),
                    )
                    .await;
                if !decision.is_allowed() {
                    // Tell the model what to do instead of letting it retry with
                    // other arguments, which would only be asked again.
                    return Ok(ToolOutput::error(format!(
                        "tool {} (risk {}) was not approved; do not retry it with other \
                         parameters, state what authorization it needs instead",
                        self.name,
                        risk.as_str()
                    ))
                    .with_details(serde_json::json!({
                        "needs_approval": true,
                        "needed_risk": risk.as_str(),
                        "denied": true,
                    })));
                }
            }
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

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}...", text.chars().take(max).collect::<String>())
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
    use super::{permitted_rank, Grants, RiskLevel};

    #[test]
    fn maps_component_ids_to_provider_safe_names() {
        assert_eq!(provider_name("scan.web-banner"), "scan_web_banner");
        assert_eq!(provider_name("hash.identify"), "hash_identify");
        assert_eq!(provider_name("payload.reverse-shell"), "payload_reverse_shell");
        assert_eq!(provider_name("a/b c"), "a_b_c");
        assert_eq!(provider_name(""), "wasm_tool");
        assert_eq!(provider_name("9tool"), "w9tool");
    }

    #[test]
    fn a_granted_tool_runs_above_the_limit() {
        let grants = Grants::new();
        assert_eq!(permitted_rank("scan.sqlmap", RiskLevel::Medium, &grants), 2);
        grants.allow_tool("scan.sqlmap");
        assert_eq!(permitted_rank("scan.sqlmap", RiskLevel::Medium, &grants), 4);
        // The grant is per tool, not per level.
        assert_eq!(permitted_rank("tmpl.scan", RiskLevel::Medium, &grants), 2);
    }

    #[test]
    fn a_raised_ceiling_covers_every_tool_up_to_that_level() {
        let grants = Grants::new();
        grants.raise_ceiling("high");
        assert_eq!(permitted_rank("scan.sqlmap", RiskLevel::Medium, &grants), 3);
        assert_eq!(permitted_rank("tmpl.scan", RiskLevel::Low, &grants), 3);
        // A lower ceiling never narrows the configured limit.
        grants.raise_ceiling("low");
        assert_eq!(permitted_rank("scan.sqlmap", RiskLevel::Medium, &grants), 2);
        // An unparsable value is ignored rather than widening anything.
        grants.raise_ceiling("bogus");
        assert_eq!(permitted_rank("scan.sqlmap", RiskLevel::Medium, &grants), 2);
    }
}
