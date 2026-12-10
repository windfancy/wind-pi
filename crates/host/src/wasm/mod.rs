//! Wasm component tools.

mod bindings;
mod dns;
pub mod faces;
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
mod text;
mod tls;
mod tool;
mod wasi;
mod wordlist;

pub use wind_pi_base::risk::RiskLevel;

/// The tier a component declares in its WIT manifest.
///
/// A free function rather than an inherent method: the level type lives in the
/// base crate, and it must not refer back to the generated bindings.
pub(crate) fn risk_from_wit(tier: bindings::plugin::windtoolkit::wt::types::RiskTier) -> RiskLevel {
    use bindings::plugin::windtoolkit::wt::types::RiskTier;
    match tier {
        RiskTier::None => RiskLevel::None,
        RiskTier::Low => RiskLevel::Low,
        RiskTier::Medium => RiskLevel::Medium,
        RiskTier::High => RiskLevel::High,
        RiskTier::Critical => RiskLevel::Critical,
    }
}
pub use runtime::{
    ComponentReport, ComponentToolReport, PluginManager, load_components, load_components_many,
    load_components_many_with_report,
};
pub use scope::{ComponentLimit, Scope};
pub use tool::provider_name;
