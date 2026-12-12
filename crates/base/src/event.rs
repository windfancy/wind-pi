//! Streaming events emitted by a provider for one assistant response.

use crate::types::{StopReason, Usage};

/// One event in the stream that becomes a single assistant message.
#[derive(Debug, Clone, PartialEq)]
pub enum AssistantEvent {
    /// Text produced by the model, in arrival order.
    TextDelta { delta: String },
    /// Reasoning text, when the endpoint exposes it.
    ThinkingDelta { delta: String },
    /// A tool call started; `index` identifies it across later events.
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    /// A fragment of the tool call's JSON arguments.
    ToolCallDelta { index: usize, delta: String },
    /// The tool call is complete; `arguments` is the full JSON text.
    ToolCallEnd { index: usize, arguments: String },
    /// End of the response with usage accounting.
    Done {
        stop_reason: StopReason,
        usage: Usage,
    },
    /// The provider failed; no `Done` follows.
    Error { message: String },
}
