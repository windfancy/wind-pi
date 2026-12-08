//! The 12 plugin-facing ports, the Rust half of `wit/plugin/*.wit`.
//!
//! One module per face: the trait, and the plain records its methods exchange.
//! Nothing here imports `crate::tools`, `crate::session` or `crate::ai`: the
//! ports are the boundary, so their types are kernel-owned and the built-in
//! adapters translate (S2). `tests/contract_snapshot.rs` keeps the traits and
//! the WIT contracts in lockstep: an interface or method that appears on one
//! side only fails the test.

pub mod budget;
pub mod channel;
pub mod command;
pub mod compactor;
pub mod context;
pub mod hook;
pub mod planner;
pub mod provider;
pub mod reflector;
pub mod renderer;
pub mod store;
pub mod tool;

/// The version every port advertises; matches `package wind-pi:plugin@1.0.0`.
pub const API_VERSION: &str = "1.0.0";
