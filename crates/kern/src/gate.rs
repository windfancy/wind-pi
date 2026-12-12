//! The risk gate as policy: who may run without asking.
//!
//! The gate only compares a tier against a [`Policy`] and asks the
//! [`Approval`] channel when the tier is above it. The policies and channels
//! live above the kernel (the built-in ceiling and the TUI panel), which is
//! what lets a plugin replace either without touching the decision point.

/// How much authorization one call needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tier(pub u8);

/// Session-scoped approvals: one tool, or a raised ceiling.
pub trait Grants: Send + Sync {
    fn allows_tool(&self, tool: &str) -> bool;
    /// The ceiling the user raised for this session, as a tier.
    fn raised_ceiling(&self) -> Option<u8>;
}

/// The decision policy: the highest tier that runs without asking.
pub trait Policy: Send + Sync {
    fn permitted(&self, tool: &str, grants: &dyn Grants) -> u8;
}

/// The built-in policy: a configured ceiling, raised by session grants.
pub struct Ceiling {
    pub limit: u8,
}

impl Policy for Ceiling {
    fn permitted(&self, tool: &str, grants: &dyn Grants) -> u8 {
        if grants.allows_tool(tool) {
            return u8::MAX;
        }
        self.limit.max(grants.raised_ceiling().unwrap_or(0))
    }
}

/// What the approval channel decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    AllowOnce,
    AllowTool,
    AllowCeiling,
    Deny,
    /// No panel answered (a non-interactive run, or the panel is gone).
    Unavailable,
}

/// One question for the approval channel.
pub struct ApprovalRequest<'a> {
    pub tool: &'a str,
    pub tier: Tier,
    /// One line plus the arguments, as the panel shows it.
    pub summary: &'a str,
}

/// The approval channel: a front end, or nothing in non-interactive modes.
pub trait Approval: Send + Sync {
    fn ask(&self, request: &ApprovalRequest<'_>) -> Decision;
}

/// What the gate decided about one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Allow,
    /// The call may not run; the reason is ready for the model.
    Deny {
        reason: String,
        needs_approval: bool,
    },
}

/// One call's decision point.
pub struct Gate<'a> {
    policy: &'a dyn Policy,
    grants: &'a dyn Grants,
    approval: Option<&'a dyn Approval>,
}

impl<'a> Gate<'a> {
    pub fn new(
        policy: &'a dyn Policy,
        grants: &'a dyn Grants,
        approval: Option<&'a dyn Approval>,
    ) -> Self {
        Self {
            policy,
            grants,
            approval,
        }
    }

    /// Whether the call may run, asking the channel when the tier is above the
    /// policy. A denial is still a decision, not an error: the caller reports
    /// it to the model.
    pub fn admit(&self, tool: &str, tier: Tier, summary: &str) -> Admission {
        if tier.0 <= self.policy.permitted(tool, self.grants) {
            return Admission::Allow;
        }
        let Some(approval) = self.approval else {
            return Admission::Deny {
                reason: format!(
                    "tool {tool} has risk {} and this run has no approval panel; \
                     pass --allow-risk {} or higher to enable it",
                    tier.0, tier.0
                ),
                needs_approval: true,
            };
        };
        let decision = approval.ask(&ApprovalRequest {
            tool,
            tier,
            summary,
        });
        match decision {
            Decision::AllowOnce | Decision::AllowTool | Decision::AllowCeiling => Admission::Allow,
            Decision::Deny => Admission::Deny {
                reason: format!(
                    "tool {tool} (risk {}) was not approved; do not retry it with other \
                     parameters, state what authorization it needs instead",
                    tier.0
                ),
                needs_approval: true,
            },
            Decision::Unavailable => Admission::Deny {
                reason: format!(
                    "tool {tool} has risk {} and no approval panel answered; the call did not run",
                    tier.0
                ),
                needs_approval: true,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoGrants;

    impl Grants for NoGrants {
        fn allows_tool(&self, _tool: &str) -> bool {
            false
        }
        fn raised_ceiling(&self) -> Option<u8> {
            None
        }
    }

    struct Granted {
        tool: String,
        ceiling: Option<u8>,
    }

    impl Grants for Granted {
        fn allows_tool(&self, tool: &str) -> bool {
            tool == self.tool
        }
        fn raised_ceiling(&self) -> Option<u8> {
            self.ceiling
        }
    }

    struct Panel(Decision);

    impl Approval for Panel {
        fn ask(&self, _request: &ApprovalRequest<'_>) -> Decision {
            self.0
        }
    }

    struct CountingPanel {
        decision: Decision,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Approval for CountingPanel {
        fn ask(&self, _request: &ApprovalRequest<'_>) -> Decision {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.decision
        }
    }

    fn gate<'a>(
        policy: &'a Ceiling,
        grants: &'a dyn Grants,
        approval: Option<&'a dyn Approval>,
    ) -> Gate<'a> {
        Gate::new(policy, grants, approval)
    }

    #[test]
    fn a_call_at_the_limit_runs_without_asking() {
        let policy = Ceiling { limit: 2 };
        let grants = NoGrants;
        let panel = CountingPanel {
            decision: Decision::Deny,
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        assert_eq!(
            gate(&policy, &grants, Some(&panel)).admit("bash", Tier(2), "run"),
            Admission::Allow
        );
        assert_eq!(
            panel.calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the panel is not asked"
        );
    }

    #[test]
    fn a_granted_tool_or_a_raised_ceiling_widens_the_policy() {
        let policy = Ceiling { limit: 2 };
        let granted = Granted {
            tool: "scan.sqlmap".to_string(),
            ceiling: None,
        };
        assert_eq!(
            gate(&policy, &granted, None).admit("scan.sqlmap", Tier(4), "scan"),
            Admission::Allow
        );
        assert!(matches!(
            gate(&policy, &granted, None).admit("tmpl.scan", Tier(4), "scan"),
            Admission::Deny {
                needs_approval: true,
                ..
            }
        ));
        let raised = Granted {
            tool: String::new(),
            ceiling: Some(3),
        };
        assert_eq!(
            gate(&policy, &raised, None).admit("tmpl.scan", Tier(3), "scan"),
            Admission::Allow
        );
        // A lower ceiling never narrows the configured limit.
        let lowered = Granted {
            tool: String::new(),
            ceiling: Some(0),
        };
        assert_eq!(
            gate(&policy, &lowered, None).admit("read", Tier(2), "read"),
            Admission::Allow
        );
    }

    #[test]
    fn without_a_panel_an_over_limit_call_is_denied_with_a_hint() {
        let policy = Ceiling { limit: 1 };
        let grants = NoGrants;
        match gate(&policy, &grants, None).admit("bash", Tier(2), "run") {
            Admission::Deny {
                reason,
                needs_approval,
            } => {
                assert!(reason.contains("--allow-risk 2"), "{reason}");
                assert!(needs_approval);
            }
            Admission::Allow => panic!("no panel, over the limit"),
        }
    }

    #[test]
    fn the_panel_answers_allow_or_deny() {
        let policy = Ceiling { limit: 1 };
        let grants = NoGrants;
        let allow = Panel(Decision::AllowOnce);
        assert_eq!(
            gate(&policy, &grants, Some(&allow)).admit("bash", Tier(3), "run"),
            Admission::Allow
        );
        let deny = Panel(Decision::Deny);
        match gate(&policy, &grants, Some(&deny)).admit("bash", Tier(3), "run") {
            Admission::Deny { reason, .. } => {
                assert!(reason.contains("do not retry"), "{reason}");
            }
            Admission::Allow => panic!("the panel denied"),
        }
        let gone = Panel(Decision::Unavailable);
        match gate(&policy, &grants, Some(&gone)).admit("bash", Tier(3), "run") {
            Admission::Deny { reason, .. } => assert!(reason.contains("did not run"), "{reason}"),
            Admission::Allow => panic!("the panel was gone"),
        }
    }
}
