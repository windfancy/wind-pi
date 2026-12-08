//! `channel` port: one UI transport (TUI, text, json, rpc).
//!
//! The receiver is polled: the loop asks for the next command instead of the
//! channel pushing into the loop.

pub trait ChannelPort: Send + Sync {
    fn send(&self, event: &UiEvent) -> Result<(), String>;
    fn receive(&self) -> Option<UiCommand>;
    fn ready(&self) -> bool;
    fn close(&self);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiEvent {
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    Submit(String),
    Cancel,
    Quit,
}
