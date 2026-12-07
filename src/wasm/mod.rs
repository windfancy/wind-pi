//! Wasm component tools.

mod bindings;
mod dns;
mod fs;
mod http;
mod listener;
mod jobs;
mod net;
mod proxy;
mod runtime;
mod scope;
mod shared;
mod state;
mod store;
mod tls;
mod tool;
mod wasi;
mod wordlist;
pub mod watch;

pub use crate::risk::RiskLevel;

impl RiskLevel {
    /// The tier a component declares in its WIT manifest.
    ///
    /// Lives here, not on the level type itself: the bindings module depends on
    /// the level type, so the level type cannot refer back to it.
    pub(crate) fn from_wit(tier: bindings::wt::windtoolkit::wt::types::RiskTier) -> Self {
        use bindings::wt::windtoolkit::wt::types::RiskTier;
        match tier {
            RiskTier::None => Self::None,
            RiskTier::Low => Self::Low,
            RiskTier::Medium => Self::Medium,
            RiskTier::High => Self::High,
            RiskTier::Critical => Self::Critical,
        }
    }
}
pub use runtime::{
    ComponentReport, ComponentToolReport, load_components, load_components_many,
    load_components_many_with_report,
};
pub use scope::{ComponentLimit, Scope};
pub use tool::provider_name;
