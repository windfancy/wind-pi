//! Turning one objective into a plan, with the model as the planner.
//!
//! One extra request, and only when `--planner recursive`: the default is
//! `static`, where the model plans implicitly by choosing its next tool call.
//! A plan is only worth producing when its steps are worth showing, so nothing
//! here runs unless it was asked for, and a planner failure falls back to
//! `static` instead of failing the run.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use wind_pi_base::event::AssistantEvent;
use wind_pi_base::plan::{NodeKind, NodeStatus, Plan, PlanNode};
use wind_pi_base::provider::ChatRequest;
use wind_pi_base::provider::Provider;
use wind_pi_base::types::{Message, Model, now_millis};

pub use wind_pi_base::modes::Planner;
/// One step as the planner returns it, before validation.
#[derive(Debug, Deserialize)]
struct PlannedNode {
    id: String,
    title: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    tool_hint: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    acceptance: Option<wind_pi_base::plan::Acceptance>,
}

#[derive(Debug, Deserialize)]
struct PlannedPlan {
    #[serde(default)]
    nodes: Vec<PlannedNode>,
}

/// One planning request: send a single user message with no tools and collect
/// the assistant text. Shared by plan generation and goal analysis.
async fn ask<P: Provider>(
    provider: &P,
    model: &Model,
    system: &str,
    user: String,
) -> Result<String> {
    let request_messages = vec![Message::User {
        content: user,
        images: Vec::new(),
        timestamp: now_millis(),
    }];
    let tools = Vec::new();
    let request = ChatRequest {
        system_prompt: system,
        messages: &request_messages,
        tools: &tools,
    };
    let mut events = provider.stream(model, request).await?;
    let mut text = String::new();
    while let Some(event) = events.recv().await {
        match event {
            AssistantEvent::TextDelta { delta } => text.push_str(&delta),
            AssistantEvent::Error { message } => bail!("planner request failed: {message}"),
            AssistantEvent::Done { .. } => break,
            _ => {}
        }
    }
    Ok(text)
}

/// Asks the model for a plan and validates it.
pub async fn generate<P: Provider>(provider: &P, model: &Model, objective: &str) -> Result<Plan> {
    let text = ask(
        provider,
        model,
        SYSTEM_PROMPT,
        format!(
            "Objective:\n{objective}\n\nBreak it into the ordered steps one coding agent will \
             take. Reply with JSON only, no prose and no code fences."
        ),
    )
    .await?;
    parse_plan(&text, objective)
}

const ANALYSIS_PROMPT: &str = "\
You analyze objectives before a coding agent starts work. Reply with one JSON object and nothing else:
{\"restated\":\"...\",\"constraints\":[\"...\"],\"definition_of_done\":[\"...\"],\"risks\":[\"...\"],\
\"criteria\":[{\"text\":\"...\",\"acceptance\":{\"kind\":\"command\",\"command\":\"cargo test\",\"expect_exit\":0}}]}
Rules:
- `restated` is one sentence stating the goal.
- `definition_of_done` lists observable, testable conditions in prose.
- `criteria` mirrors those conditions but binds each to an OBJECTIVE check that a \
coding agent can run to prove it: an `acceptance` of \
{\"kind\":\"command\",\"command\":\"<shell>\"} (add `expect_exit`, \
`stdout_contains`), or {\"kind\":\"artifact\",\"path\":\"<file>\"} (add `min_bytes`). \
Prefer a real command over prose; if a condition cannot be checked by a command or \
artifact, omit that criterion.
- `constraints` and `risks` are short lists; use empty arrays when none apply.
- No prose, no markdown.";

/// Stage 1 of goal mode: turn the objective into a structured analysis whose
/// `definition_of_done` becomes the plan's verification criteria.
pub async fn analyze<P: Provider>(
    provider: &P,
    model: &Model,
    objective: &str,
) -> Result<wind_pi_base::plan::ObjectiveAnalysis> {
    let text = ask(
        provider,
        model,
        ANALYSIS_PROMPT,
        format!("Objective:\n{objective}\n\nAnalyze it. Reply with JSON only."),
    )
    .await?;
    let json = extract_json(&text).context("the analyzer did not return a JSON object")?;
    serde_json::from_str(json).context("the analyzer returned malformed JSON")
}

pub const SYSTEM_PROMPT: &str = "\
You plan work for a coding agent. Reply with one JSON object and nothing else:

{\"nodes\": [{\"id\": \"kebab-case\", \"title\": \"one line\", \"kind\": \"step\", \
\"tool_hint\": \"read\", \"depends_on\": []}]}

Rules:
- 2 to 8 steps, in the order they will be taken.
- `id` is unique, kebab-case, and mentions what the step does.
- `depends_on` lists ids of earlier steps; omit it when the order is enough.
- `kind` is `step`, `approval` (only for an irreversible action a human must allow) or `check`.
- A `check` node MUST carry `acceptance`, an object that proves it: \
{\"kind\":\"command\",\"command\":\"cargo test\",\"expect_exit\":0} or \
{\"kind\":\"artifact\",\"path\":\"dist/app\"}. Without it the plan is rejected.
- `tool_hint` is a tool name when the step clearly needs one; omit it otherwise.
- No prose, no markdown.";

/// Parses and validates a planner reply. Never trusts the model with the shape.
pub fn parse_plan(text: &str, objective: &str) -> Result<Plan> {
    let json = extract_json(text).context("the planner did not return a JSON object")?;
    let planned: PlannedPlan =
        serde_json::from_str(json).context("the planner returned malformed JSON")?;
    validate(planned, objective)
}

/// Models wrap JSON in fences even when told not to, so look inside first.
fn extract_json(text: &str) -> Option<&str> {
    if let Some(start) = text.find("```json") {
        let rest = &text[start + "```json".len()..];
        if let Some(end) = rest.find("```") {
            return Some(rest[..end].trim());
        }
    }
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then(|| &text[start..=end])
}

fn validate(planned: PlannedPlan, objective: &str) -> Result<Plan> {
    if planned.nodes.is_empty() {
        bail!("the planner returned no steps");
    }
    let mut ids: HashSet<&str> = HashSet::new();
    for node in &planned.nodes {
        if node.id.trim().is_empty() {
            bail!("a planned step has no id");
        }
        if node.title.trim().is_empty() {
            bail!("planned step {} has no title", node.id);
        }
        if !ids.insert(node.id.as_str()) {
            bail!("duplicate step id: {}", node.id);
        }
        // A check node with no way to verify it is only a label. Reject it
        // rather than letting the run report success on an unproven step.
        if node.kind.as_deref() == Some("check") && node.acceptance.is_none() {
            bail!("check step {} has no acceptance", node.id);
        }
    }
    for node in &planned.nodes {
        for dependency in &node.depends_on {
            if !ids.contains(dependency.as_str()) {
                bail!("step {} depends on unknown step {dependency}", node.id);
            }
        }
    }
    if has_cycle(&planned.nodes) {
        bail!("the plan's steps depend on each other in a cycle");
    }

    let nodes = planned
        .nodes
        .into_iter()
        .map(|node| PlanNode {
            id: node.id,
            title: node.title,
            kind: match node.kind.as_deref() {
                Some("approval") => NodeKind::Approval,
                Some("check") => NodeKind::Check,
                _ => NodeKind::Step,
            },
            status: NodeStatus::Pending,
            attempt: 0,
            max_attempts: 2,
            depends_on: node.depends_on,
            tool_hint: node.tool_hint,
            blocked: None,
            result: None,
            acceptance: node.acceptance,
            verdict: None,
            started_at_ms: None,
            finished_at_ms: None,
        })
        .collect();
    Ok(Plan::new(objective, nodes))
}

/// Kahn's algorithm: whatever cannot be settled is in a cycle.
fn has_cycle(nodes: &[PlannedNode]) -> bool {
    let mut settled: HashSet<&str> = HashSet::new();
    loop {
        let before = settled.len();
        for node in nodes {
            if settled.contains(node.id.as_str()) {
                continue;
            }
            if node
                .depends_on
                .iter()
                .all(|dependency| settled.contains(dependency.as_str()))
            {
                settled.insert(node.id.as_str());
            }
        }
        if settled.len() == before {
            return settled.len() != nodes.len();
        }
    }
}

/// The plan as context for the model: the next step and what follows.
pub fn outline(plan: &Plan) -> String {
    let mut lines = vec![format!("Plan: {}", plan.objective)];
    for (index, node) in plan.nodes.iter().enumerate() {
        let mark = match node.status {
            NodeStatus::Done => "[done]",
            NodeStatus::Skipped => "[skipped]",
            NodeStatus::Running => "[now]",
            NodeStatus::Ready => "[next]",
            NodeStatus::Blocked => "[waiting]",
            NodeStatus::Failed => "[failed]",
            NodeStatus::Pending => "[later]",
        };
        let hint = node
            .tool_hint
            .as_deref()
            .map(|hint| format!(" ({hint})"))
            .unwrap_or_default();
        lines.push(format!("{}. {mark} {}{hint}", index + 1, node.title));
    }
    lines.push(
        "Work through the steps in order and say which step you are on. Do not skip a step \
         unless it is impossible; say why instead."
            .to_string(),
    );
    lines.join("\n")
}

/// The planner makes exactly one request and never trusts the reply's shape.
#[cfg(test)]
mod request_tests {
    use super::*;
    use wind_pi_base::types::{StopReason, Usage};

    struct FakeProvider(String);

    impl Provider for FakeProvider {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn stream(
            &self,
            _model: &Model,
            _request: ChatRequest<'_>,
        ) -> impl Future<Output = Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>>>
        + Send
        + 'static {
            let text = self.0.clone();
            async move {
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                let _ = tx.send(AssistantEvent::TextDelta { delta: text });
                let _ = tx.send(AssistantEvent::Done {
                    stop_reason: StopReason::Stop,
                    usage: Usage::default(),
                });
                Ok(rx)
            }
        }
    }

    fn model() -> Model {
        Model {
            id: "test-model".to_string(),
            base_url: "http://localhost".to_string(),
            api_key: "test-key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        }
    }

    #[tokio::test]
    async fn a_reply_becomes_a_plan() {
        let provider = FakeProvider(
            r#"{"nodes":[{"id":"read","title":"Read it","tool_hint":"read"},{"id":"fix","title":"Fix it","depends_on":["read"]}]}"#
                .to_string(),
        );
        let plan = generate(&provider, &model(), "fix the bug").await.unwrap();
        assert_eq!(plan.objective, "fix the bug");
        assert_eq!(plan.nodes.len(), 2);
        assert_eq!(plan.next_ready().unwrap().id, "read");
    }

    #[tokio::test]
    async fn a_provider_error_fails_the_plan() {
        struct Broken;

        impl Provider for Broken {
            fn name(&self) -> &'static str {
                "broken"
            }

            // See above: `async fn` cannot satisfy the `'static` bound here.
            #[allow(clippy::manual_async_fn)]
            fn stream(
                &self,
                _model: &Model,
                _request: ChatRequest<'_>,
            ) -> impl std::future::Future<
                Output = Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>>,
            > + Send
            + 'static {
                async move {
                    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                    let _ = tx.send(AssistantEvent::Error {
                        message: "boom".to_string(),
                    });
                    Ok(rx)
                }
            }
        }

        let error = generate(&Broken, &model(), "objective").await.unwrap_err();
        assert!(error.to_string().contains("planner request failed"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(nodes: &str) -> String {
        format!("{{\"nodes\": [{nodes}]}}")
    }

    #[test]
    fn a_valid_plan_becomes_ready_steps() {
        let text = json(
            r#"{"id":"read-the-code","title":"Read the code","tool_hint":"read"},
               {"id":"fix-it","title":"Fix it","depends_on":["read-the-code"]}"#,
        );
        let plan = parse_plan(&text, "fix the bug").unwrap();
        assert_eq!(plan.objective, "fix the bug");
        assert_eq!(plan.nodes.len(), 2);
        assert_eq!(plan.nodes[0].status, NodeStatus::Ready);
        assert_eq!(plan.nodes[1].status, NodeStatus::Pending);
        assert_eq!(plan.nodes[0].tool_hint.as_deref(), Some("read"));
    }

    #[test]
    fn a_fenced_reply_is_still_parsed() {
        let text = format!(
            "Here you go:\n```json\n{}\n```\n",
            json(r#"{"id":"a","title":"Do a thing"}"#)
        );
        assert!(parse_plan(&text, "objective").is_ok());
    }

    #[test]
    fn missing_fields_are_rejected() {
        assert!(parse_plan(&json(r#"{"title":"no id"}"#), "o").is_err());
        assert!(parse_plan(&json(r#"{"id":"a"}"#), "o").is_err());
        assert!(parse_plan(&json(""), "o").is_err());
        assert!(parse_plan("no json here", "o").is_err());
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let text = json(r#"{"id":"a","title":"one"},{"id":"a","title":"two"}"#);
        assert!(
            parse_plan(&text, "o")
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
    }

    #[test]
    fn an_unknown_dependency_is_rejected() {
        let text = json(r#"{"id":"a","title":"one","depends_on":["ghost"]}"#);
        assert!(
            parse_plan(&text, "o")
                .unwrap_err()
                .to_string()
                .contains("unknown step")
        );
    }

    #[test]
    fn a_cycle_is_rejected() {
        let text = json(
            r#"{"id":"a","title":"one","depends_on":["b"]},
               {"id":"b","title":"two","depends_on":["a"]}"#,
        );
        assert!(
            parse_plan(&text, "o")
                .unwrap_err()
                .to_string()
                .contains("cycle")
        );
    }

    #[test]
    fn approval_steps_keep_their_kind() {
        let text = json(r#"{"id":"a","title":"delete it","kind":"approval"}"#);
        let plan = parse_plan(&text, "o").unwrap();
        assert_eq!(plan.nodes[0].kind, NodeKind::Approval);
    }

    #[test]
    fn the_outline_marks_the_next_step() {
        let text =
            json(r#"{"id":"a","title":"first"},{"id":"b","title":"second","depends_on":["a"]}"#);
        let plan = parse_plan(&text, "o").unwrap();
        let rendered = outline(&plan);
        assert!(rendered.contains("[next] first"), "{rendered}");
        assert!(rendered.contains("[later] second"), "{rendered}");
    }

    #[test]
    fn the_planner_names_round_trip() {
        for value in ["static", "recursive"] {
            assert_eq!(Planner::parse(value).unwrap().as_str(), value);
        }
        assert_eq!(Planner::parse("nonsense"), None);
    }
}
