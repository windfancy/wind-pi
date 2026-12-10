//! `command` port: slash commands, exposed as `cmd.<name>` action ids so a
//! plugin command can be bound in `keybindings.json`.

use std::future::Future;
use std::pin::Pin;

pub type RunFuture<'a> = Pin<Box<dyn Future<Output = CommandOutcome> + Send + 'a>>;

pub trait CommandPort: Send + Sync {
    fn list(&self) -> Vec<CommandSpec>;
    fn run<'a>(&'a self, name: &'a str, args: &'a str) -> RunFuture<'a>;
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
