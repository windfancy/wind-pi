//! `command` port: slash commands, exposed as `cmd.<name>` action ids so a
//! plugin command can be bound in `keybindings.json`.

pub trait CommandPort: Send + Sync {
    fn list(&self) -> Vec<CommandSpec>;
    fn run(&self, name: &str, args: &str) -> CommandOutcome;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    Done(String),
    Error(String),
}
