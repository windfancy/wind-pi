//! A component that answers the `budget` face.
//!
//! It is the smallest complete 12-face plugin: `init` names the face it
//! exports, and `budget-check` is a pure policy over the state the host
//! passes in. Build with:
//!
//! ```text
//! cargo build -p budget-plugin --target wasm32-wasip2 --release
//! ```

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "budget-plugin",
    generate_all,
});

use exports::wind_pi::plugin::budget::{BudgetAction, BudgetState};
use exports::wind_pi::plugin::init::Registration;

struct Component;

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "budget".to_string(),
            handle: 0,
            priority: 10,
            version: "1.0.0".to_string(),
        }])
    }
}

impl exports::wind_pi::plugin::budget::Guest for Component {
    /// Winds down at half the turn budget, always lands, never overrides the
    /// host's own stop. A deliberately different policy from the built-in.
    fn budget_check(_handle: u32, state: BudgetState) -> BudgetAction {
        if state.wound_down {
            return BudgetAction::Stop("plugin: already wound down".to_string());
        }
        let half = state.max_turns / 2;
        if state.max_turns > 0 && state.turns >= half {
            return BudgetAction::WindDown("plugin: half the turn budget is used".to_string());
        }
        BudgetAction::Continue
    }
}

export!(Component);
