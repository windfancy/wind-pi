//! Agent events shared by the TUI, print mode, and the JSON/RPC interfaces.

use crate::ai::types::{AssistantMessage, Message, ToolCall};
use crate::tools::ToolOutput;

/// One observable step of an agent run. Borrowed so event plumbing does not
/// allocate per token.
pub enum AgentEvent<'a> {
    AgentStart,
    TurnStart {
        turn: usize,
    },
    TextDelta {
        delta: &'a str,
    },
    ThinkingDelta {
        delta: &'a str,
    },
    MessageStart {
        message: &'a Message,
    },
    MessageEnd {
        message: &'a Message,
    },
    ToolExecutionStart {
        call: &'a ToolCall,
    },
    ToolExecutionEnd {
        call: &'a ToolCall,
        output: &'a ToolOutput,
    },
    TurnEnd {
        message: &'a AssistantMessage,
        tool_results: &'a [Message],
    },
    AgentEnd,
}
