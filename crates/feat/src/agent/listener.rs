//! Callbacks a front end implements to observe an agent run.

use crate::agent::events::AgentEvent;
use wind_pi_base::types::{AssistantMessage, Message, ToolCall};
use wind_pi_base::tools::ToolOutput;

/// Observes one agent run.
///
/// `on_event` receives the full event stream and dispatches to the convenience
/// callbacks below; front ends that need every event (JSON mode, RPC) override
/// `on_event` itself.
pub trait AgentListener: Send {
    fn on_event(&mut self, event: AgentEvent<'_>) {
        match event {
            AgentEvent::TurnStart { turn } => self.on_turn_start(turn),
            AgentEvent::TextDelta { delta } => self.on_text_delta(delta),
            AgentEvent::ThinkingDelta { delta } => self.on_thinking_delta(delta),
            AgentEvent::MessageEnd { message } => self.on_message(message),
            AgentEvent::ToolExecutionStart { call } => self.on_tool_start(call),
            AgentEvent::ToolExecutionEnd { call, output } => self.on_tool_end(call, output),
            AgentEvent::TurnEnd { message, .. } => self.on_assistant_message(message),
            AgentEvent::PlanStep { id, title, done } => self.on_plan_step(id, title, done),
            AgentEvent::PlanVerdict { verdict } => self.on_plan_verdict(verdict),
            AgentEvent::PlanReplanned { revision, reason } => {
                self.on_plan_replanned(revision, reason)
            }
            AgentEvent::GoalOutcome { outcome } => self.on_goal_outcome(outcome),
            AgentEvent::AgentStart
            | AgentEvent::MessageStart { .. }
            | AgentEvent::AgentEnd => {}
        }
    }

    fn on_turn_start(&mut self, _turn: usize) {}

    fn on_text_delta(&mut self, _delta: &str) {}

    fn on_thinking_delta(&mut self, _delta: &str) {}

    /// A message was appended to the transcript (assistant or tool result).
    fn on_message(&mut self, _message: &Message) {}

    /// The assistant message of a turn is complete, with tool calls resolved.
    fn on_assistant_message(&mut self, _message: &AssistantMessage) {}

    fn on_tool_start(&mut self, _call: &ToolCall) {}

    fn on_tool_end(&mut self, _call: &ToolCall, _output: &ToolOutput) {}

    /// A plan step changed state.
    fn on_plan_step(&mut self, _id: &str, _title: &str, _done: bool) {}

    /// A quantified verdict for the run is available.
    fn on_plan_verdict(&mut self, _verdict: &wind_pi_base::plan::PlanVerdict) {}

    /// The plan was replaced after a replan.
    fn on_plan_replanned(&mut self, _revision: u32, _reason: &str) {}

    /// The goal run reached a terminal outcome.
    fn on_goal_outcome(&mut self, _outcome: &wind_pi_base::plan::GoalOutcome) {}
}
