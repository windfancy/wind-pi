//! Contract guards for the goal-mode JSON shapes.
//!
//! These mirror the exact examples the planner and analyzer prompts ask the
//! model to emit, so a prompt/serde drift fails here rather than at runtime.
//! The analyzer supplies structured `criteria`, each bound to an objective
//! `acceptance`; if that shape stops parsing, goal mode silently loses its
//! definition of done.

use wind_pi_base::plan::{CriterionSpec, ObjectiveAnalysis};

#[test]
fn criterion_spec_json_parses() {
    let json = r#"{"text":"tests pass","acceptance":{"kind":"command","command":"cargo test","expect_exit":0}}"#;
    let spec: CriterionSpec = serde_json::from_str(json).expect("criterion spec parses");
    assert_eq!(spec.text, "tests pass");
    assert!(spec.acceptance.is_some());
}

#[test]
fn analysis_with_criteria_parses() {
    let json = r#"{"restated":"x","constraints":[],"definition_of_done":["tests pass"],"risks":[],"criteria":[{"text":"tests pass","acceptance":{"kind":"artifact","path":"out"}}]}"#;
    let analysis: ObjectiveAnalysis =
        serde_json::from_str(json).expect("analysis parses");
    assert_eq!(analysis.criteria.len(), 1);
    assert!(analysis.criteria[0].acceptance.is_some());
}

#[test]
fn analysis_without_criteria_still_parses() {
    // An analyzer that only gives prose must not break deserialization; those
    // criteria become Deferred and can never self-certify.
    let json = r#"{"restated":"x","constraints":[],"definition_of_done":["tests pass"],"risks":[]}"#;
    let analysis: ObjectiveAnalysis = serde_json::from_str(json).expect("prose-only parses");
    assert!(analysis.criteria.is_empty());
    assert_eq!(analysis.definition_of_done.len(), 1);
}
