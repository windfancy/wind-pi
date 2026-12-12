//! Agent events shared by the TUI, print mode, and the JSON/RPC interfaces.

use wind_pi_base::tools::ToolOutput;
use wind_pi_base::types::{AssistantMessage, Message, ToolCall};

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
    /// A plan step started or finished; the id and title are enough for the
    /// UI to render progress without owning the plan.
    PlanStep {
        id: &'a str,
        title: &'a str,
        done: bool,
    },
    PlanVerdict {
        verdict: &'a wind_pi_base::plan::PlanVerdict,
    },
    PlanReplanned {
        revision: u32,
        reason: &'a str,
    },
    GoalOutcome {
        outcome: &'a wind_pi_base::plan::GoalOutcome,
    },
    AgentEnd,
}
