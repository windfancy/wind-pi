//! The reflection policy: what to do after one turn came back wrong.
//!
//! The loop used to hand every failure to the model and stop at the first one
//! the provider could not retry. These rules cover the cases the model cannot
//! notice by itself: a reply cut off by the output limit, a stream that broke
//! mid-answer, and the same call repeated without new information.
//!
//! The policy is a small enum rather than a trait object: the implementations
//! are ours, the loop stays a plain loop, and `async fn` in a trait would not be
//! dyn-compatible anyway.

use wind_pi_base::types::StopReason;

/// What the loop should do after one turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reflect {
    Accept,
    Retry(Adjust),
}

/// The correction a retry carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adjust {
    /// The reply was cut off by the output limit; ask for less.
    Shorter,
    /// The stream broke after some text arrived; ask to continue from there.
    Continue,
    /// The model repeated a call; say it made no progress.
    Nudge,
}

impl Adjust {
    /// The message injected before the retry.
    ///
    /// Written as a user turn: providers disagree about a second system
    /// message, and this is a correction from the harness, not a new goal.
    pub fn note(self) -> &'static str {
        match self {
            Self::Shorter => {
                "Your previous reply was cut off by the output limit. Continue with a shorter \
                 answer, and split long tool arguments into smaller calls."
            }
            Self::Continue => {
                "Your previous reply was interrupted before it finished. Continue from where it \
                 stopped; do not repeat what you already wrote."
            }
            Self::Nudge => {
                "The last tool call repeated one you already made, with the same arguments and \
                 the same result. It produced no new information; change the approach or explain \
                 what is blocking you."
            }
        }
    }

    fn slot(self) -> usize {
        match self {
            Self::Shorter => 0,
            Self::Continue => 1,
            Self::Nudge => 2,
        }
    }
}

pub use wind_pi_base::modes::Reflector;

/// The rule policy, implemented for the shared selector.
pub trait ReflectPolicy {
    fn after_turn(self, facts: &TurnFacts, tried: &mut Tried) -> Reflect;
    fn repeated_call_note(self, count: usize, tried: &mut Tried) -> Option<&'static str>;
}

impl ReflectPolicy for Reflector {
    /// What to do after a turn that failed or produced no tool calls.
    ///
    /// `tried` makes each correction happen at most once per run: a second
    /// retry of the same kind means the correction did not work, and repeating
    /// it only spends tokens.
    fn after_turn(self, facts: &TurnFacts, tried: &mut Tried) -> Reflect {
        if self == Self::None {
            return Reflect::Accept;
        }
        // The stream broke after text arrived: the model has a partial answer
        // and can continue it, instead of the run failing with that text lost.
        if facts.stop_reason == StopReason::Error && facts.has_content {
            return tried.claim(Adjust::Continue);
        }
        // The output limit cut a reply that made no tool call: there is nothing
        // to feed back, so the model has to be asked to try again shorter.
        if facts.stop_reason == StopReason::Length && facts.tool_calls == 0 {
            return tried.claim(Adjust::Shorter);
        }
        Reflect::Accept
    }

    /// The note to inject when the most repeated call in this run was made
    /// `count` times, at most once per run.
    fn repeated_call_note(self, count: usize, tried: &mut Tried) -> Option<&'static str> {
        if self == Self::None || count < 2 {
            return None;
        }
        match tried.claim(Adjust::Nudge) {
            Reflect::Retry(adjust) => Some(adjust.note()),
            Reflect::Accept => None,
        }
    }
}

/// One turn as the reflector sees it.
#[derive(Debug, Clone, Copy)]
pub struct TurnFacts {
    pub stop_reason: StopReason,
    pub has_content: bool,
    pub tool_calls: usize,
}

/// Corrections already applied in this run.
#[derive(Debug, Default)]
pub struct Tried {
    seen: [bool; 3],
}

impl Tried {
    /// The claimed corrections as stable names, for crossing a plugin boundary.
    pub fn claimed_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for (name, adjust) in [
            ("shorter", Adjust::Shorter),
            ("continue", Adjust::Continue),
            ("nudge", Adjust::Nudge),
        ] {
            if self.seen[adjust.slot()] {
                names.push(name.to_string());
            }
        }
        names
    }

    /// Rebuilds the "already claimed" set from names carried across a plugin
    /// boundary. Unknown names are ignored so a newer plugin cannot inject a
    /// correction this host does not know.
    pub fn with_claimed(names: &[String]) -> Self {
        let mut tried = Self::default();
        for name in names {
            match name.as_str() {
                "shorter" => tried.claim(Adjust::Shorter),
                "continue" => tried.claim(Adjust::Continue),
                "nudge" => tried.claim(Adjust::Nudge),
                _ => Reflect::Accept,
            };
        }
        tried
    }

    pub fn claim(&mut self, adjust: Adjust) -> Reflect {
        let slot = &mut self.seen[adjust.slot()];
        if *slot {
            return Reflect::Accept;
        }
        *slot = true;
        Reflect::Retry(adjust)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(stop_reason: StopReason, has_content: bool, tool_calls: usize) -> TurnFacts {
        TurnFacts {
            stop_reason,
            has_content,
            tool_calls,
        }
    }

    #[test]
    fn none_never_interferes() {
        let mut tried = Tried::default();
        let outcome = Reflector::None.after_turn(
            &facts(StopReason::Error, true, 0),
            &mut tried,
        );
        assert_eq!(outcome, Reflect::Accept);
        assert_eq!(
            Reflector::None.repeated_call_note(5, &mut tried),
            None
        );
    }

    #[test]
    fn an_interrupted_reply_with_text_is_continued_once() {
        let mut tried = Tried::default();
        let turn = facts(StopReason::Error, true, 0);
        assert_eq!(
            Reflector::Rule.after_turn(&turn, &mut tried),
            Reflect::Retry(Adjust::Continue)
        );
        assert_eq!(
            Reflector::Rule.after_turn(&turn, &mut tried),
            Reflect::Accept,
            "the same correction is not repeated"
        );
    }

    #[test]
    fn an_interrupted_empty_reply_is_not_continued() {
        let mut tried = Tried::default();
        assert_eq!(
            Reflector::Rule.after_turn(&facts(StopReason::Error, false, 0), &mut tried),
            Reflect::Accept
        );
    }

    #[test]
    fn a_truncated_reply_without_tool_calls_is_retried_shorter() {
        let mut tried = Tried::default();
        assert_eq!(
            Reflector::Rule.after_turn(&facts(StopReason::Length, true, 0), &mut tried),
            Reflect::Retry(Adjust::Shorter)
        );
    }

    #[test]
    fn a_truncated_tool_call_is_left_to_the_fed_back_error() {
        let mut tried = Tried::default();
        assert_eq!(
            Reflector::Rule.after_turn(&facts(StopReason::Length, true, 2), &mut tried),
            Reflect::Accept,
            "the tool results already tell the model what happened"
        );
    }

    #[test]
    fn a_repeated_call_is_nudged_once() {
        let mut tried = Tried::default();
        assert_eq!(
            Reflector::Rule.repeated_call_note(2, &mut tried),
            Some(Adjust::Nudge.note())
        );
        assert_eq!(Reflector::Rule.repeated_call_note(3, &mut tried), None);
        assert_eq!(
            Reflector::Rule.repeated_call_note(9, &mut tried),
            None,
            "only the first repeat is worth a message"
        );
    }

    #[test]
    fn a_single_call_is_not_a_repeat() {
        let mut tried = Tried::default();
        assert_eq!(Reflector::Rule.repeated_call_note(1, &mut tried), None);
    }
}
