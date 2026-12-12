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
    /// Higher wins when the prompt runs out of room.
    pub priority: u8,
    pub tag: Option<String>,
    /// Allocated before the sections that are not reserved.
    ///
    /// The tool rules and the memory section are what make a turn work at all;
    /// the skill list is recallable and may be dropped. Reserving is separate
    /// from `priority` because priority also decides where the section lands in
    /// the prompt, and the memory section belongs last even though it must not
    /// be the first thing dropped.
    pub reserved: bool,
}
