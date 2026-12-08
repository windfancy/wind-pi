//! Turn budget: when to stop opening turns, and how to land.
//!
//! `max_turns` used to fail the run with an error once the limit was reached,
//! which threw away the opportunity to tell the model to finish. The budget
//! now hands out one final turn without tools so the answer is summarised
//! instead of cut off.

/// The note injected before the final, tool-free turn.
pub const WIND_DOWN_NOTE: &str = "Turn budget reached. Do not start new work; finish now with \
     what you have. Summarize what is done, what remains, and the next step. No tools are \
     available in this turn.";

/// What the loop should do before opening another turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Continue,
    /// The turn limit is reached: inject [`WIND_DOWN_NOTE`] and run one final
    /// turn without tools.
    WindDown,
    /// The wind-down turn has happened; end the run.
    Stop,
}

/// The turn budget of one run. `max_turns == 0` means unlimited, matching the
/// `--max-turns` flag.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    max_turns: usize,
    wound_down: bool,
}

impl Budget {
    pub fn new(max_turns: usize) -> Self {
        Self {
            max_turns,
            wound_down: false,
        }
    }

    /// The action for a turn index: `turns` is the number already taken.
    pub fn check(&mut self, turns: usize) -> Action {
        if self.max_turns == 0 || turns < self.max_turns {
            return Action::Continue;
        }
        if self.wound_down {
            return Action::Stop;
        }
        self.wound_down = true;
        Action::WindDown
    }

    /// Whether the next request may advertise tools. False once the wind-down
    /// turn has started: the model must answer instead of starting new work.
    pub fn tools_allowed(&self) -> bool {
        !self.wound_down
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winds_down_once_then_stops() {
        let mut budget = Budget::new(2);
        assert_eq!(budget.check(0), Action::Continue);
        assert!(budget.tools_allowed());
        assert_eq!(budget.check(1), Action::Continue);
        assert_eq!(budget.check(2), Action::WindDown);
        assert!(!budget.tools_allowed());
        assert_eq!(budget.check(2), Action::Stop);
        assert_eq!(budget.check(3), Action::Stop);
    }

    #[test]
    fn zero_means_unlimited() {
        let mut budget = Budget::new(0);
        for turns in [0, 1, 1000] {
            assert_eq!(budget.check(turns), Action::Continue);
            assert!(budget.tools_allowed());
        }
    }

    #[test]
    fn a_budget_of_one_still_lands() {
        let mut budget = Budget::new(1);
        assert_eq!(budget.check(0), Action::Continue);
        assert_eq!(budget.check(1), Action::WindDown);
    }
}
