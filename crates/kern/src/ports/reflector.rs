//! `reflector` port: the turn-exit check (R1–R4 in the rule reflector).

pub trait ReflectorPort: Send + Sync {
    fn after_turn(&self, turn: &TurnFacts) -> Verdict;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFacts {
    pub turn: u64,
    /// `error` / `length` / `stop` — see `wind_pi_base::types::StopReason`.
    pub stop_reason: String,
    /// R1: a broken stream after text arrived can continue from that text.
    pub has_content: bool,
    /// R2: a length cut without tool calls must be asked to answer shorter.
    pub tool_calls: u64,
    /// R3 corrections already claimed this run (e.g. `continue`, `shorter`).
    /// A snapshot: the caller owns the mutable `Tried` and writes it back.
    pub tried: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Accept,
    Retry(String),
    Abandon(String),
}
