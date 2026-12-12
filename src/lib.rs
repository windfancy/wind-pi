//! wind-pi: a minimal coding agent in Rust.
//!
//! The layers are `ai` (messages, models, streaming providers), `agent` (the
//! tool-calling loop), `tools` (file and shell tools), plus the CLI.

pub use wind_pi_feat::agent;
pub mod assembly;
pub mod auth;
pub use wind_pi_base::ai;
pub mod cli;
pub use wind_pi_base::compaction;
pub use wind_pi_base::components;
pub use wind_pi_base::credentials;
pub use wind_pi_base::input;
pub use wind_pi_base::lock;
pub use wind_pi_base::paths;
pub use wind_pi_ui::keybindings;
pub mod plugin_assembly;
pub use wind_pi_feat::memory;
pub use wind_pi_host::mcp;
pub mod memory_cli;
pub use wind_pi_base::config;
pub use wind_pi_base::models;
pub use wind_pi_base::profiles;
pub use wind_pi_base::providers;
pub use wind_pi_feat::context;
pub use wind_pi_feat::prompt;
pub use wind_pi_kern::ports;
pub use wind_pi_ui::channel;
pub mod setup;
pub use wind_pi_base::risk;
pub use wind_pi_feat::resources;
pub use wind_pi_ui::renderers;
pub mod session;
pub mod store_bridge;
pub use wind_pi_base::settings;
pub use wind_pi_base::tools;
pub use wind_pi_base::trust;
pub use wind_pi_feat::share;
pub use wind_pi_host::wasm;
pub use wind_pi_ui::tui;

#[cfg(test)]
pub(crate) mod test_support;
