//! The agent layer: transcript state and the tool-calling loop.

pub mod budget;
pub mod events;
pub mod listener;
pub mod queue;
pub mod plan;
pub mod planner;
pub mod reflect;
pub mod run;
pub mod summary;

use std::path::PathBuf;

use tokio_util::sync::CancellationToken;

use crate::ai::types::Message;
use crate::tools::{ApprovalHandle, QuestionHandle};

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
#[derive(Debug, Clone)]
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
    pub grants: crate::tools::Grants,
    /// Interactive question channel for `ask_question`. None means the tool
    /// reports that no front end is attached instead of waiting.
    pub questions: Option<QuestionHandle>,
    /// Steering and follow-up messages queued while the run is in progress.
    pub queue: MessageQueue,
    /// Compaction policy used when a request overflows the model window.
    pub compaction: crate::compaction::CompactionSettings,
    /// What to do after a turn that failed or stopped without a tool call.
    pub reflector: crate::agent::reflect::Reflector,
}
