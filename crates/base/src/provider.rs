//! The provider vocabulary: one request and the streaming trait.
//!
//! The trait lives below the protocol implementations so the agent loop and
//! the compaction code can name a provider without depending on a specific
//! backend.

use std::future::Future;

use anyhow::Result;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::event::AssistantEvent;
use crate::types::{Message, Model, ToolSpec};

/// One LLM request: system prompt, transcript slice, and tool declarations.
#[derive(Debug, Clone, Copy)]
pub struct ChatRequest<'a> {
    pub system_prompt: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
}

/// A streaming chat backend. Events arrive in the order the agent loop needs
/// them; the final `Done` or `Error` event closes the stream.
pub trait Provider: Send + Sync {
    /// Name recorded on assistant messages, e.g. `openai-completions`.
    fn name(&self) -> &'static str {
        "custom"
    }

    /// Starts a request. The returned future owns its request data, so the
    /// caller may drop the borrowed request after this call returns.
    fn stream(
        &self,
        model: &Model,
        request: ChatRequest<'_>,
    ) -> impl Future<Output = Result<UnboundedReceiver<AssistantEvent>>> + Send + 'static;
}
