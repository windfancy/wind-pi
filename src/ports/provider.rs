//! `provider` port: models plus a pull-based chunk stream.
//!
//! `next(max)` returns a batch: a token per boundary crossing would dominate
//! the cost of small models.

pub trait ProviderPort: Send + Sync {
    fn models(&self, base_url: &str) -> Vec<ModelInfo>;
    fn start(&self, request: &ProviderRequest) -> Result<Box<dyn ChunkStream>, String>;
}

pub trait ChunkStream: Send {
    fn next(&mut self, max: usize) -> Vec<Chunk>;
    fn close(&mut self);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub context_window: u64,
}

/// Messages and tools stay JSON strings: their shape follows each provider
/// protocol and must not leak into the port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRequest {
    pub model: String,
    pub messages: String,
    pub tools: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub kind: ChunkKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkKind {
    Text,
    Thinking,
    ToolCall,
    Done,
}
