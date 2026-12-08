//! `context` port: one source of prompt sections (AGENTS.md, skills, memory).
//!
//! The host orders by `priority`, trims to the budget and lets a later source
//! with the same `tag` replace an earlier one.

pub trait ContextPort: Send + Sync {
    fn build(&self, input: &ContextInput) -> Vec<Section>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextInput {
    pub cwd: String,
    pub model: String,
    pub budget: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    pub content: String,
    pub priority: u8,
    pub tag: Option<String>,
}
