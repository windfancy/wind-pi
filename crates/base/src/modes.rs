//! Mode selectors shared by configuration and the policies.
//!
//! The values live here so `config` can parse them without depending on the
//! feature layer that implements the behaviour.

/// Which reflection rules run at the end of a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reflector {
    /// No rule fires; the loop behaves as it did before reflection existed.
    #[default]
    None,
    /// The built-in rule set.
    Rule,
}

impl Reflector {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Some(Self::None),
            "rule" | "rules" => Some(Self::Rule),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Rule => "rule",
        }
    }
}

/// Which planner runs before the loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Planner {
    /// No planning pass: the model chooses its next tool call directly.
    #[default]
    Static,
    /// One request turns the objective into a plan before the loop runs.
    Recursive,
}

impl Planner {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "static" | "off" => Some(Self::Static),
            "recursive" | "plan" => Some(Self::Recursive),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Recursive => "recursive",
        }
    }
}
