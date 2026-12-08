//! The base layer: domain types every built-in feature shares.
//!
//! Nothing here knows about the interface, the agent loop or a runtime. The
//! types are the vocabulary of the provider, tool and storage faces, so they
//! live below the implementations that use them.

pub mod compaction;
pub mod components;
pub mod modes;
pub mod event;
pub mod paths;
pub mod plan;
pub mod provider;
pub mod pull;
pub mod risk;
pub mod credentials;
pub mod ai;
pub mod config;
pub mod models;
pub mod profiles;
pub mod providers;
pub mod settings;
pub mod input;
pub mod trust;
pub mod lock;
pub mod session;
pub mod tools;

#[cfg(test)]
pub(crate) mod test_support;
pub mod types;
