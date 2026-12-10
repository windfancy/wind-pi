//! `budget` port: the turn and token budget, consulted before each turn.

pub trait BudgetPort: Send + Sync {
    fn check(&self, state: &BudgetState) -> BudgetAction;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetState {
    pub turns: u64,
    pub max_turns: u64,
    pub used_tokens: u64,
    pub budget_tokens: u64,
    /// Set by the caller after the tool-free wind-down turn was injected.
    /// Kept in the state, not in the port, so the port stays a pure policy.
    pub wound_down: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BudgetAction {
    Continue,
    /// Tell the model to finish within the remaining budget.
    WindDown(String),
    Stop(String),
}
