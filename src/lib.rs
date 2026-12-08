//! wind-pi: a minimal coding agent in Rust.
//!
//! The layers are `ai` (messages, models, streaming providers), `agent` (the
//! tool-calling loop), `tools` (file and shell tools), plus the CLI.

pub mod agent;
pub mod assembly;
pub mod auth;
pub mod ai;
pub mod cli;
pub mod compaction;
pub mod credentials;
pub mod input;
pub mod keybindings;
pub mod lock;
pub mod mcp;
pub mod memory;
pub mod models;
pub mod channel;
pub mod config;
pub mod context;
pub use wind_pi_kern::ports;
pub mod prompt;
pub mod profiles;
pub mod providers;
pub mod setup;
pub mod renderers;
pub mod resources;
pub mod risk;
pub mod session;
pub mod share;
pub mod settings;
pub mod tools;
pub mod trust;
pub mod wasm;
pub mod tui;

#[cfg(test)]
pub(crate) mod test_support;

