//! `provider` port: models plus a pull-based chunk stream.
//!
//! `next(max)` returns a batch: a token per boundary crossing would dominate
//! the cost of small models. Both methods are asynchronous on the Rust side so
//! the kernel loop can drive a provider without a thread or a nested runtime;
//! the WIT face stays synchronous and the carrier (a WASM or process host)
//! bridges the wait.

use std::future::Future;
use std::pin::Pin;

/// One request to open a stream.
pub type StartFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Box<dyn ChunkStream>, String>> + Send + 'a>>;

/// One batch from a stream.
pub type NextFuture<'a> = Pin<Box<dyn Future<Output = Vec<Chunk>> + Send + 'a>>;

/// One batch of a whole response.
pub type RespondFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<Chunk>, String>> + Send + 'a>>;

pub trait ProviderPort: Send + Sync {
    fn models(&self, base_url: &str) -> Vec<ModelInfo>;
    fn start<'a>(&'a self, request: &'a ProviderRequest) -> StartFuture<'a>;

    /// One batch: the whole response pulled and returned, for a host that does
    /// not keep a stream between calls.
    fn respond<'a>(&'a self, _request: &'a ProviderRequest) -> RespondFuture<'a> {
        Box::pin(async { Err("this provider does not answer in one batch".to_string()) })
    }
}

pub trait ChunkStream: Send {
    fn next<'a>(&'a mut self, max: usize) -> NextFuture<'a>;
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
    /// The system prompt is separate from the transcript: providers that
    /// accept it as its own field must not have to guess.
    pub system_prompt: String,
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
