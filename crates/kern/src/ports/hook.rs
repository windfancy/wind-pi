//! `hook` port: interceptable events, run serially by priority.
//!
//! A hook may rewrite the payload or deny the action, and it runs after the
//! gate, so it can never authorise what the gate refused.

pub trait HookPort: Send + Sync {
    fn priority(&self) -> u32;
    fn on_event(&self, event: &HookEvent) -> HookVerdict;
}

/// Payloads are JSON strings: the event set grows, and the content is not
/// expressible as a stable record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookEvent {
    ToolCall(String),
    ToolResult(String),
    BeforeRequest(String),
    AfterTurn(String),
    BeforeCompact(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookVerdict {
    Allow,
    Modify(String),
    Deny(String),
}
