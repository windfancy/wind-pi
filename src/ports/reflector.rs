//! `reflector` port: the turn-exit check (R1–R4 in the rule reflector).

pub trait ReflectorPort: Send + Sync {
    fn after_turn(&self, turn: &TurnFacts) -> Verdict;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFacts {
    pub turn: u64,
    pub stop_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    Retry(String),
    Abandon(String),
}
