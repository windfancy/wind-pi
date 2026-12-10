//! `tool` port: one source of tools, whether built in, WASM or a process.
//!
//! A call crosses the port with JSON arguments and a reply that keeps the
//! structured details and images the interface needs, so a built-in and a
//! plugin answer with the same shape.

use std::future::Future;
use std::pin::Pin;

/// A tool call in flight; the carrier decides whether it resolves inside the
/// process or across a WASM/process boundary.
pub type ToolFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ToolReply, String>> + Send + 'a>>;

/// The tier of one call, which a component may raise from the arguments.
pub type RiskFuture<'a> = Pin<Box<dyn Future<Output = RiskTier> + Send + 'a>>;

pub trait ToolPort: Send + Sync {
    fn list(&self) -> Vec<ToolSpec>;
    fn call<'a>(&'a self, call: &'a ToolCall) -> ToolFuture<'a>;
    /// The static tier `tool` declares.
    ///
    /// One source may answer for several tools, so the name is part of the
    /// question; a single-tool adapter ignores it.
    fn risk(&self, tool: &str) -> RiskTier;
    /// The tier for one call; a component may raise it from the arguments.
    fn call_risk<'a>(&'a self, call: &'a ToolCall) -> RiskFuture<'a>;
    /// Side-effect-free summary the loader uses as a probe and the approval
    /// panel shows.
    fn summary(&self, tool: &str) -> String;
    /// Whether this tool may run next to another call in one batch.
    fn concurrency_safe(&self, tool: &str) -> bool {
        let _ = tool;
        true
    }
    /// Extra system-prompt text the tool's component wants injected.
    fn prompt_section(&self, tool: &str) -> Option<String> {
        let _ = tool;
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub id: String,
    /// One line for the model directory; falls back to `description`.
    pub brief: Option<String>,
    pub description: String,
    /// JSON Schema of the arguments, kept as a string on the wire.
    pub parameters: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub arguments: String,
    /// Set when the arguments could not be parsed before the call was made.
    pub arguments_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolReply {
    pub content: String,
    pub is_error: bool,
    /// Structured result for the interface (truncation, exit code, diff), JSON.
    pub details: Option<String>,
    /// Images attached to the result (a file read as an image).
    pub images: Vec<ImageData>,
}

impl ToolReply {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            details: None,
            images: Vec::new(),
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            details: None,
            images: Vec::new(),
        }
    }
}

/// One image attached to a tool result; `data` is base64, matching the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageData {
    pub mime: String,
    pub data: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RiskTier {
    None,
    Low,
    Medium,
    High,
    Critical,
}

impl RiskTier {
    /// Position on the none→critical scale, shared with the gate.
    pub fn rank(self) -> u8 {
        self as u8
    }
}
