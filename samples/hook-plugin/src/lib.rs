//! A component that answers the `hook` face.
//!
//! It denies any request whose payload mentions a sentinel string, and allows
//! everything else. Hooks run after the gate, so this can only tighten.

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "hook-plugin",
    generate_all,
});

use exports::wind_pi::plugin::hook::{HookEvent, HookVerdict};
use exports::wind_pi::plugin::init::Registration;

struct Component;

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "hook".to_string(),
            handle: 0,
            priority: 100,
            version: "1.0.0".to_string(),
        }])
    }
}

impl exports::wind_pi::plugin::hook::Guest for Component {
    fn hook_priority(_handle: u32) -> u32 {
        100
    }

    fn hook_on_event(_handle: u32, event: HookEvent) -> HookVerdict {
        let payload = match &event {
            HookEvent::ToolCall(text)
            | HookEvent::ToolResult(text)
            | HookEvent::BeforeRequest(text)
            | HookEvent::AfterTurn(text)
            | HookEvent::BeforeCompact(text) => text,
        };
        if payload.contains("DENY-ME") {
            return HookVerdict::Deny("payload contains the sentinel".to_string());
        }
        HookVerdict::Allow
    }
}

export!(Component);
