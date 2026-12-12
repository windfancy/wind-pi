//! The base layer: domain types every built-in feature shares.
//!
//! Nothing here knows about the interface, the agent loop or a runtime. The
//! types are the vocabulary of the provider, tool and storage faces, so they
//! live below the implementations that use them.

pub mod ai;
pub mod compaction;
pub mod components;
pub mod config;
pub mod credentials;
pub mod event;
pub mod input;
pub mod lock;
pub mod models;
pub mod modes;
pub mod paths;
pub mod plan;
pub mod profiles;
pub mod provider;
pub mod providers;
pub mod pull;
pub mod risk;
pub mod session;
pub mod settings;
pub mod tokens;
pub mod tools;
pub mod trust;

#[cfg(test)]
pub(crate) mod test_support;
pub mod types;
