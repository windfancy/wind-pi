//! The kernel layer: the 12 plugin faces, the slot registry and the bus.
//!
//! Nothing here names a tool, a session entry or a provider: the port records
//! are kernel-owned, and the built-in implementations translate. That is what
//! lets a built-in, a WASM component and a process plugin share one call site.
//!
//! The guards in `tests/architecture.rs` scan this crate for IO crates and for
//! references to the business modules.

pub mod assembly;
pub mod bus;
pub mod gate;
pub mod ports;
pub mod registry;
pub mod slot;
pub mod turn;

pub use assembly::{Assembled, ComponentSpec, Loader, Manifest, build};
pub use bus::{Bus, Event};
pub use gate::{
    Admission, Approval, ApprovalRequest, Ceiling, Decision, Gate, Grants, Policy, Tier,
};
pub use registry::Registry;
pub use slot::{Extension, Kind, Slot, SlotState};
pub use turn::{ToolOutcome, TurnOutcome, TurnRequest, run_turn};
