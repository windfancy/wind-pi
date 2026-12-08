//! `tool` port: one source of tools, whether built in, WASM or a process.

pub trait ToolPort: Send + Sync {
    fn list(&self) -> Vec<ToolSpec>;
    fn call(&self, call: &ToolCall) -> Result<ToolReply, String>;
    fn risk(&self, call: &ToolCall) -> RiskTier;
    /// Side-effect-free summary the loader uses as a probe.
    fn summary(&self) -> String;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub id: String,
    pub description: String,
    /// JSON Schema of the arguments, kept as a string on the wire.
    pub parameters: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolReply {
    pub content: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RiskTier {
    None,
    Low,
    Medium,
    High,
    Critical,
}
