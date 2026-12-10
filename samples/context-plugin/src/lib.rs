//! A component that answers the `context` face.
//!
//! It adds one low-priority section naming the workspace, which the host
//! orders and trims with every other source.

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "context-plugin",
    generate_all,
});

use exports::wind_pi::plugin::context::{ContextInput, Section};
use exports::wind_pi::plugin::init::Registration;

struct Component;

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "context".to_string(),
            handle: 0,
            priority: 10,
            version: "1.0.0".to_string(),
        }])
    }
}

impl exports::wind_pi::plugin::context::Guest for Component {
    fn context_build(_handle: u32, input: ContextInput) -> Vec<Section> {
        if input.budget == 0 {
            return Vec::new();
        }
        vec![Section {
            id: "plugin.workspace".to_string(),
            content: format!(
                "This workspace is {}. The active model is {}.",
                input.cwd, input.model
            ),
            priority: 200,
            tag: Some("plugin-workspace".to_string()),
        }]
    }
}

export!(Component);
