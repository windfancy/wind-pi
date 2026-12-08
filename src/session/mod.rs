//! Persistent sessions: an entry tree with a pluggable store.
//!
//! The domain — entries, branched transcripts, the manager, exports and the
//! backends — lives in `wind_pi_base::session`; this module keeps the importer
//! and re-exports every path the root crate and its callers use.

pub mod import;

pub use wind_pi_base::session::*;
