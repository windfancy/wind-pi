//! Persistent sessions: an entry tree with a pluggable store.
//!
//! The domain — entries, branched transcripts, the manager, exports and the
//! backends — lives in `wind_pi_base::session`; this module re-exports every
//! path the root crate and its callers use. The JSONL→database importer is gone:
//! sessions are imported from inside a session (`/session import <path>`).

pub use wind_pi_base::session::*;
