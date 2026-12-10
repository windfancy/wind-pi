//! A component that answers the `planner` face.
//!
//! It returns the JSON shape `parse_plan` accepts, so the host can turn the
//! reply into the same structured plan a model would produce.

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "planner-plugin",
    generate_all,
});

use exports::wind_pi::plugin::init::Registration;
use exports::wind_pi::plugin::planner::Objective;

struct Component;

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "planner".to_string(),
            handle: 0,
            priority: 10,
            version: "1.0.0".to_string(),
        }])
    }
}

impl exports::wind_pi::plugin::planner::Guest for Component {
    fn planner_plan(_handle: u32, objective: Objective) -> Result<String, String> {
        if objective.text.trim().is_empty() {
            return Err("the objective is empty".to_string());
        }
        Ok(format!(
            r#"{{"nodes":[{{"id":"read","title":"read the current state"}},{{"id":"change","title":"make the change","depends_on":["read"]}}]}}"#
        ))
    }

    fn planner_replan(_handle: u32, previous: String, feedback: String) -> Result<String, String> {
        if feedback.trim().is_empty() {
            return Ok(previous);
        }
        Ok(format!(
            r#"{{"nodes":[{{"id":"revise","title":"address the feedback: {}"}}]}}"#,
            feedback.trim().replace('"', "'")
        ))
    }
}

export!(Component);
