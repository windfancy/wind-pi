//! The agent layer: transcript state and the tool-calling loop.

pub use crate::budget;
pub mod events;
pub mod listener;
pub mod queue;
pub use wind_pi_base::plan;
pub use crate::planner;
pub use crate::reflect;
pub mod run;
pub mod summary;

use std::path::PathBuf;

use tokio_util::sync::CancellationToken;

use wind_pi_base::types::Message;
use wind_pi_base::tools::{ApprovalHandle, QuestionHandle};

pub use events::AgentEvent;
pub use listener::AgentListener;
pub use queue::MessageQueue;
pub use run::run_agent_loop;

/// Conversation state carried across user turns.
#[derive(Debug, Default)]
pub struct AgentContext {
    pub messages: Vec<Message>,
}

impl AgentContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops the transcript; the next turn starts a fresh conversation.
    pub fn clear(&mut self) {
        self.messages.clear();
    }
}

/// Everything a run needs besides the provider, model, tools, and context.
#[derive(Clone)]
pub struct AgentConfig {
    pub system_prompt: String,
    pub max_turns: usize,
    pub cwd: PathBuf,
    /// Cancels the run at the next event, tool boundary, or awaited call.
    pub cancel: CancellationToken,
    /// Token window used to drop old turns from each request; 0 disables pruning.
    pub context_tokens: usize,
    /// Human approval channel. None means high-risk tools fail closed.
    pub approval: Option<ApprovalHandle>,
    /// Session-scoped approvals already given through the approval panel.
    pub grants: wind_pi_base::tools::Grants,
    /// Interactive question channel for `ask_question`. None means the tool
    /// reports that no front end is attached instead of waiting.
    pub questions: Option<QuestionHandle>,
    /// Steering and follow-up messages queued while the run is in progress.
    pub queue: MessageQueue,
    /// Compaction policy used when a request overflows the model window.
    pub compaction: wind_pi_base::compaction::CompactionSettings,
    /// What to do after a turn that failed or stopped without a tool call.
    pub reflector: crate::agent::reflect::Reflector,
    /// Optional plugin faces. When present, the loop asks them instead of the
    /// built-in rule implementations; `None` keeps the direct path used by
    /// tests and callers that do not assemble a registry.
    pub budget_face: Option<std::sync::Arc<dyn wind_pi_kern::ports::budget::BudgetPort>>,
    pub reflector_face: Option<std::sync::Arc<dyn wind_pi_kern::ports::reflector::ReflectorPort>>,
    /// Hook faces, consulted at key points in the loop when assembled.
    pub hook_registry: Option<std::sync::Arc<wind_pi_kern::Registry>>,
    /// Optional plan driver. When present the loop advances plan nodes at turn
    /// boundaries; Mutex keeps AgentConfig cloneable while the driver owns
    /// mutable plan state.
    pub plan_driver: Option<std::sync::Arc<tokio::sync::Mutex<crate::plan_driver::PlanDriver>>>,
    /// Optional goal loop. When present and enabled, an all-done plan is
    /// judged against the definition of done before the run ends.
    pub goal_loop: Option<std::sync::Arc<tokio::sync::Mutex<crate::goal_loop::GoalLoop>>>,
}
