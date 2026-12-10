//! A component that answers the `reflector` face.
//!
//! Its rule differs from the built-in on purpose: it only retries a broken
//! stream that already produced text, and only once per run.

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "reflector-plugin",
    generate_all,
});

use exports::wind_pi::plugin::init::Registration;
use exports::wind_pi::plugin::reflector::{TurnFacts, Verdict};

struct Component;

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "reflector".to_string(),
            handle: 0,
            priority: 10,
            version: "1.0.0".to_string(),
        }])
    }
}

impl exports::wind_pi::plugin::reflector::Guest for Component {
    fn reflector_after_turn(_handle: u32, turn: TurnFacts) -> Verdict {
        let already = turn.tried.iter().any(|name| name == "continue");
        if turn.stop_reason == "error" && turn.has_content && !already {
            return Verdict::Retry("continue".to_string());
        }
        Verdict::Accept
    }
}

export!(Component);
