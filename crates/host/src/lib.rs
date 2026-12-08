//! The host layer: the carriers that load plugins from outside the process.
//!
//! A WASM component and an MCP server both produce the same `Tool` contract the
//! base layer defines; this crate translates their protocols and nothing above
//! it knows which carrier produced a call.

pub mod mcp;
pub mod assembly;
pub mod plugin;
pub mod plugin_wasm;
pub mod wasm;

#[cfg(test)]
pub(crate) mod test_support;
