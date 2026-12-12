//! The risk gate: the one place that decides whether a call may run.
//!
//! Every source of tools goes through it — built-in, WASM component, MCP — so
//! the decision cannot depend on which module produced the tool. Before this,
//! only component tools consulted the risk ceiling; `bash` and MCP tools ran at
//! whatever level the model asked for.

use tokio_util::sync::CancellationToken;

use crate::risk::RiskLevel;
use crate::tools::{ApprovalHandle, Grants, ToolOutput};

/// What the gate decided about one call.
pub enum Admission {
    Allow,
    Deny(ToolOutput),
}

/// How much risk may run without asking.
///
/// The built-in policy is the `--allow-risk` ceiling raised by session grants;
/// another policy (a plugin's, for example) is plugged in through
/// [`Gate::with_policy`] and changes only this decision, never the audit or
/// the approval panel.
pub trait RiskPolicy: Send + Sync {
    /// The highest rank that runs without a fresh approval for `tool`.
    fn permitted_rank(&self, tool: &str, grants: &Grants) -> u8;
}

/// The built-in ceiling: the configured limit, raised per tool or for the whole
/// session by grants.
pub struct CeilingPolicy {
    pub limit: RiskLevel,
}

impl RiskPolicy for CeilingPolicy {
    fn permitted_rank(&self, tool: &str, grants: &Grants) -> u8 {
        if grants.allows_tool(tool) {
            return RiskLevel::Critical.rank();
        }
        let raised = grants
            .ceiling()
            .and_then(|text| RiskLevel::parse(&text))
            .map(RiskLevel::rank)
            .unwrap_or(0);
        self.limit.rank().max(raised)
    }
}

/// Decides one call, borrowing the run's grants and approval channel.
pub struct Gate<'a> {
    policy: Policy<'a>,
    grants: &'a Grants,
    approval: Option<&'a ApprovalHandle>,
}

enum Policy<'a> {
    Ceiling(RiskLevel),
    Custom(&'a dyn RiskPolicy),
}

impl Policy<'_> {
    fn permitted_rank(&self, tool: &str, grants: &Grants) -> u8 {
        match self {
            Self::Ceiling(limit) => CeilingPolicy { limit: *limit }.permitted_rank(tool, grants),
            Self::Custom(policy) => policy.permitted_rank(tool, grants),
        }
    }
}

impl<'a> Gate<'a> {
    pub fn new(limit: RiskLevel, grants: &'a Grants, approval: Option<&'a ApprovalHandle>) -> Self {
        Self {
            policy: Policy::Ceiling(limit),
            grants,
            approval,
        }
    }

    /// Builds a gate around a replacement policy.
    pub fn with_policy(
        policy: &'a dyn RiskPolicy,
        grants: &'a Grants,
        approval: Option<&'a ApprovalHandle>,
    ) -> Self {
        Self {
            policy: Policy::Custom(policy),
            grants,
            approval,
        }
    }

    /// The highest level that runs without a fresh approval for `tool`.
    fn permitted_rank(&self, tool: &str) -> u8 {
        self.policy.permitted_rank(tool, self.grants)
    }

    /// Whether the call may run, asking the panel when it may not.
    ///
    /// A denied call still becomes a tool result: the model has to learn what
    /// authorization is missing, not that the tool does not exist.
    pub async fn admit(
        &self,
        tool: &str,
        risk: RiskLevel,
        description: &str,
        arguments: &serde_json::Value,
        cancel: &CancellationToken,
    ) -> Admission {
        if risk.rank() <= self.permitted_rank(tool) {
            return Admission::Allow;
        }
        let summary = format!(
            "{}\nargs: {}",
            description.lines().next().unwrap_or(description),
            truncate(&arguments.to_string(), 300)
        );
        let Some(approval) = self.approval else {
            // Non-interactive modes have no panel: say so, instead of reporting
            // a denial the user never made.
            return Admission::Deny(
                ToolOutput::error(format!(
                    "tool {tool} has risk {} and this run has no approval panel; \
                     pass --allow-risk {} or higher to enable it",
                    risk.as_str(),
                    risk.as_str()
                ))
                .with_details(serde_json::json!({
                    "needs_approval": true,
                    "needed_risk": risk.as_str(),
                    "approval_channel": false,
                })),
            );
        };
        let decision = approval
            .request(tool.to_string(), risk.as_str().to_string(), summary, cancel)
            .await;
        if decision.is_allowed() {
            return Admission::Allow;
        }
        // Tell the model what to do instead of letting it retry with other
        // arguments, which would only be asked again.
        Admission::Deny(
            ToolOutput::error(format!(
                "tool {tool} (risk {}) was not approved; do not retry it with other \
                 parameters, state what authorization it needs instead",
                risk.as_str()
            ))
            .with_details(serde_json::json!({
                "needs_approval": true,
                "needed_risk": risk.as_str(),
                "denied": true,
            })),
        )
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}...", text.chars().take(max).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{ApprovalDecision, ApprovalRequest};
    use tokio::sync::mpsc;

    fn never_approves() -> ApprovalHandle {
        let (tx, mut rx) = mpsc::unbounded_channel::<ApprovalRequest>();
        tokio::spawn(async move {
            while let Some(request) = rx.recv().await {
                let _ = request.responder.send(ApprovalDecision::Deny);
            }
        });
        ApprovalHandle::new(tx)
    }

    fn admits_always() -> ApprovalHandle {
        let (tx, mut rx) = mpsc::unbounded_channel::<ApprovalRequest>();
        tokio::spawn(async move {
            while let Some(request) = rx.recv().await {
                let _ = request.responder.send(ApprovalDecision::AllowOnce);
            }
        });
        ApprovalHandle::new(tx)
    }

    fn arguments() -> serde_json::Value {
        serde_json::json!({ "command": "id" })
    }

    #[test]
    fn a_granted_tool_runs_above_the_limit() {
        let grants = Grants::new();
        let gate = Gate::new(RiskLevel::Medium, &grants, None);
        assert_eq!(gate.permitted_rank("scan.sqlmap"), 2);
        grants.allow_tool("scan.sqlmap");
        assert_eq!(gate.permitted_rank("scan.sqlmap"), 4);
        // The grant is per tool, not per level.
        assert_eq!(gate.permitted_rank("tmpl.scan"), 2);
    }

    #[test]
    fn a_raised_ceiling_covers_every_tool_up_to_that_level() {
        let grants = Grants::new();
        let gate = Gate::new(RiskLevel::Medium, &grants, None);
        grants.raise_ceiling("high");
        assert_eq!(gate.permitted_rank("scan.sqlmap"), 3);
        assert_eq!(gate.permitted_rank("tmpl.scan"), 3);
        // A lower ceiling never narrows the configured limit.
        grants.raise_ceiling("low");
        assert_eq!(gate.permitted_rank("scan.sqlmap"), 2);
        // An unparsable value is ignored rather than widening anything.
        grants.raise_ceiling("bogus");
        assert_eq!(gate.permitted_rank("scan.sqlmap"), 2);
    }

    #[tokio::test]
    async fn a_call_at_the_limit_runs_without_asking() {
        let grants = Grants::new();
        let approval = never_approves();
        let gate = Gate::new(RiskLevel::Medium, &grants, Some(&approval));
        let cancel = CancellationToken::new();
        match gate
            .admit(
                "bash",
                RiskLevel::Medium,
                "run a command",
                &arguments(),
                &cancel,
            )
            .await
        {
            Admission::Allow => {}
            Admission::Deny(_) => panic!("a call at the limit must run"),
        }
    }

    #[tokio::test]
    async fn without_a_panel_an_over_limit_call_is_denied_with_a_hint() {
        let grants = Grants::new();
        let gate = Gate::new(RiskLevel::Low, &grants, None);
        let cancel = CancellationToken::new();
        match gate
            .admit(
                "bash",
                RiskLevel::Medium,
                "run a command",
                &arguments(),
                &cancel,
            )
            .await
        {
            Admission::Deny(output) => {
                assert!(output.is_error);
                assert!(
                    output.text.contains("--allow-risk medium"),
                    "{}",
                    output.text
                );
                let details = output.details.unwrap();
                assert_eq!(details["needs_approval"], true);
                assert_eq!(details["approval_channel"], false);
            }
            Admission::Allow => panic!("without a panel the call must not run"),
        }
    }

    #[tokio::test]
    async fn a_denied_call_tells_the_model_not_to_retry() {
        let grants = Grants::new();
        let approval = never_approves();
        let gate = Gate::new(RiskLevel::Medium, &grants, Some(&approval));
        let cancel = CancellationToken::new();
        match gate
            .admit(
                "scan.sqlmap",
                RiskLevel::Critical,
                "shell out through sqlmap",
                &arguments(),
                &cancel,
            )
            .await
        {
            Admission::Deny(output) => {
                assert!(output.text.contains("do not retry"), "{}", output.text);
                assert_eq!(output.details.unwrap()["denied"], true);
            }
            Admission::Allow => panic!("the panel denied the call"),
        }
    }

    #[tokio::test]
    async fn a_replacement_policy_decides_instead_of_the_ceiling() {
        struct Nothing;
        impl RiskPolicy for Nothing {
            fn permitted_rank(&self, _tool: &str, _grants: &Grants) -> u8 {
                0
            }
        }
        struct Everything;
        impl RiskPolicy for Everything {
            fn permitted_rank(&self, _tool: &str, _grants: &Grants) -> u8 {
                RiskLevel::Critical.rank()
            }
        }

        let grants = Grants::new();
        let cancel = CancellationToken::new();
        let nothing = Nothing;
        let gate = Gate::with_policy(&nothing, &grants, None);
        match gate
            .admit("read", RiskLevel::Low, "read a file", &arguments(), &cancel)
            .await
        {
            Admission::Deny(output) => {
                assert!(output.text.contains("--allow-risk low"), "{}", output.text)
            }
            Admission::Allow => panic!("the policy permits nothing"),
        }

        let everything = Everything;
        let gate = Gate::with_policy(&everything, &grants, None);
        assert!(matches!(
            gate.admit("bash", RiskLevel::Critical, "run", &arguments(), &cancel)
                .await,
            Admission::Allow
        ));
    }

    #[tokio::test]
    async fn an_approval_lets_the_call_through() {
        let grants = Grants::new();
        let approval = admits_always();
        let gate = Gate::new(RiskLevel::Medium, &grants, Some(&approval));
        let cancel = CancellationToken::new();
        match gate
            .admit(
                "scan.sqlmap",
                RiskLevel::Critical,
                "shell out through sqlmap",
                &arguments(),
                &cancel,
            )
            .await
        {
            Admission::Allow => {}
            Admission::Deny(_) => panic!("the panel approved the call"),
        }
    }
}
