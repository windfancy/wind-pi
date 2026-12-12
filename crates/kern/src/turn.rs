//! One turn: pull a provider stream, run the calls it asks for, collect replies.
//!
//! The kernel does not know the wire shape of a tool call: the provider port
//! encodes one as `Chunk::ToolCall` whose text is JSON
//! (`{"id": "...", "name": "...", "arguments": {...}}`), and this loop decodes
//! it back into the `(id, name, arguments)` triple the tool port takes.

use serde_json::Value;

use crate::gate::{Admission, Gate, Tier};
use crate::ports::provider::{ChunkKind, ProviderPort, ProviderRequest};
use crate::ports::tool::{ToolCall, ToolPort, ToolReply, ToolSpec};

/// What one turn needs.
pub struct TurnRequest {
    pub model: String,
    /// The transcript as JSON; the kernel does not interpret it.
    pub messages: String,
    pub tools: Vec<ToolSpec>,
}

/// One tool result of a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutcome {
    pub call_id: String,
    pub name: String,
    pub reply: ToolReply,
}

/// What one turn produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnOutcome {
    pub text: String,
    pub thinking: String,
    pub tools: Vec<ToolOutcome>,
}

/// Runs one turn: pull the stream to its end, then run each call in order.
///
/// A denied call still becomes a result: the model has to learn what
/// authorization is missing, not that the tool does not exist.
pub async fn run_turn(
    provider: &dyn ProviderPort,
    tools: &dyn ToolPort,
    gate: &Gate<'_>,
    request: &TurnRequest,
) -> Result<TurnOutcome, String> {
    let tool_list: serde_json::Value = request
        .tools
        .iter()
        .map(|spec| {
            serde_json::json!({
                "id": spec.id,
                "brief": spec.brief,
                "description": spec.description,
                "parameters": spec.parameters,
            })
        })
        .collect();
    let mut stream = provider
        .start(&ProviderRequest {
            model: request.model.clone(),
            messages: request.messages.clone(),
            system_prompt: String::new(),
            tools: tool_list.to_string(),
        })
        .await?;

    let mut outcome = TurnOutcome::default();
    let mut calls = Vec::new();
    let mut finished = false;
    while !finished {
        let chunks = stream.next(64).await;
        if chunks.is_empty() {
            break;
        }
        for chunk in chunks {
            match chunk.kind {
                ChunkKind::Text => outcome.text.push_str(&chunk.text),
                ChunkKind::Thinking => outcome.thinking.push_str(&chunk.text),
                ChunkKind::ToolCall => calls.push(parse_call(&chunk.text)?),
                ChunkKind::Done => finished = true,
            }
        }
    }
    stream.close();

    for call in calls {
        let arguments = call.arguments.clone();
        let tier = Tier(tools.risk(&call.name) as u8);
        let reply = match gate.admit(&call.name, tier, &arguments) {
            Admission::Allow => {
                tools
                    .call(&ToolCall {
                        id: call.id.clone(),
                        arguments,
                        arguments_error: None,
                    })
                    .await?
            }
            Admission::Deny { reason, .. } => ToolReply {
                content: reason,
                is_error: true,
                details: None,
                images: Vec::new(),
            },
        };
        outcome.tools.push(ToolOutcome {
            call_id: call.id,
            name: call.name,
            reply,
        });
    }
    Ok(outcome)
}

struct CallRequest {
    id: String,
    name: String,
    arguments: String,
}

fn parse_call(text: &str) -> Result<CallRequest, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("tool call is not JSON: {error}"))?;
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("call_0")
        .to_string();
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .ok_or("tool call has no name")?
        .to_string();
    let arguments = match value.get("arguments") {
        Some(arguments) => arguments.to_string(),
        None => "{}".to_string(),
    };
    Ok(CallRequest {
        id,
        name,
        arguments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::{Ceiling, Decision, Grants};
    use crate::ports::provider::{Chunk, ChunkStream};
    use crate::ports::tool::{RiskFuture, RiskTier, ToolFuture};
    use std::collections::VecDeque;

    struct Scripted {
        batches: std::sync::Mutex<VecDeque<Vec<Chunk>>>,
    }

    impl Scripted {
        fn new(batches: Vec<Vec<Chunk>>) -> Self {
            Self {
                batches: std::sync::Mutex::new(batches.into()),
            }
        }
    }

    impl ProviderPort for Scripted {
        fn models(&self, _base_url: &str) -> Vec<crate::ports::provider::ModelInfo> {
            Vec::new()
        }
        fn start<'a>(
            &'a self,
            _request: &'a ProviderRequest,
        ) -> crate::ports::provider::StartFuture<'a> {
            Box::pin(async move {
                let batches = std::mem::take(&mut *self.batches.lock().expect("script lock"));
                Ok(Box::new(ScriptedStream { batches }) as Box<dyn ChunkStream>)
            })
        }
    }

    struct ScriptedStream {
        batches: VecDeque<Vec<Chunk>>,
    }

    impl ChunkStream for ScriptedStream {
        fn next<'a>(&'a mut self, _max: usize) -> crate::ports::provider::NextFuture<'a> {
            Box::pin(async move { self.batches.pop_front().unwrap_or_default() })
        }
        fn close(&mut self) {}
    }

    struct NoGrants;

    impl Grants for NoGrants {
        fn allows_tool(&self, _tool: &str) -> bool {
            false
        }
        fn raised_ceiling(&self) -> Option<u8> {
            None
        }
    }

    struct Panel(Decision);

    impl crate::gate::Approval for Panel {
        fn ask(&self, _request: &crate::gate::ApprovalRequest<'_>) -> Decision {
            self.0
        }
    }

    struct FakeTool {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl Default for FakeTool {
        fn default() -> Self {
            Self {
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }
    }

    impl ToolPort for FakeTool {
        fn list(&self) -> Vec<ToolSpec> {
            vec![ToolSpec {
                id: "echo".to_string(),
                brief: None,
                description: String::new(),
                parameters: "{}".to_string(),
            }]
        }
        fn call<'a>(&'a self, call: &'a ToolCall) -> ToolFuture<'a> {
            Box::pin(async move {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(ToolReply {
                    content: format!("echo:{}", call.arguments),
                    is_error: false,
                    details: None,
                    images: Vec::new(),
                })
            })
        }
        fn risk(&self, _tool: &str) -> RiskTier {
            RiskTier::Medium
        }
        fn call_risk<'a>(&'a self, _call: &'a ToolCall) -> RiskFuture<'a> {
            Box::pin(async move { RiskTier::Medium })
        }
        fn summary(&self, _tool: &str) -> String {
            "echo".to_string()
        }
    }

    fn text(text: &str) -> Vec<Chunk> {
        vec![
            Chunk {
                kind: ChunkKind::Text,
                text: text.to_string(),
            },
            Chunk {
                kind: ChunkKind::Done,
                text: String::new(),
            },
        ]
    }

    fn tool_call(id: &str, name: &str) -> Vec<Chunk> {
        vec![
            Chunk {
                kind: ChunkKind::ToolCall,
                text: format!(r#"{{"id":"{id}","name":"{name}","arguments":{{"x":1}}}}"#),
            },
            Chunk {
                kind: ChunkKind::Done,
                text: String::new(),
            },
        ]
    }

    fn request() -> TurnRequest {
        TurnRequest {
            model: "test".to_string(),
            messages: "[]".to_string(),
            tools: Vec::new(),
        }
    }

    fn gate<'a>(grants: &'a NoGrants, approval: Option<&'a dyn crate::gate::Approval>) -> Gate<'a> {
        let policy: &'a Ceiling = Box::leak(Box::new(Ceiling { limit: 2 }));
        Gate::new(policy, grants, approval)
    }

    #[tokio::test]
    async fn a_text_only_turn_returns_the_text() {
        let provider = Scripted::new(vec![text("hello")]);
        let tools = FakeTool::default();
        let grants = NoGrants;
        let outcome = run_turn(&provider, &tools, &gate(&grants, None), &request())
            .await
            .unwrap();
        assert_eq!(outcome.text, "hello");
        assert!(outcome.tools.is_empty());
        assert_eq!(tools.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_requested_call_runs_after_admission() {
        let provider = Scripted::new(vec![tool_call("call_1", "echo")]);
        let tools = FakeTool::default();
        let grants = NoGrants;
        let outcome = run_turn(&provider, &tools, &gate(&grants, None), &request())
            .await
            .unwrap();
        assert_eq!(tools.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(outcome.tools.len(), 1);
        assert_eq!(outcome.tools[0].call_id, "call_1");
        assert_eq!(outcome.tools[0].reply.content, r#"echo:{"x":1}"#);
        assert!(!outcome.tools[0].reply.is_error);
    }

    #[tokio::test]
    async fn a_denied_call_is_reported_not_run() {
        let provider = Scripted::new(vec![tool_call("call_1", "echo")]);
        let tools = FakeTool::default();
        let grants = NoGrants;
        let policy = Ceiling { limit: 0 };
        let gate = Gate::new(&policy, &grants, None);
        let outcome = run_turn(&provider, &tools, &gate, &request())
            .await
            .unwrap();
        assert_eq!(
            tools.calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the tool must not run"
        );
        assert!(outcome.tools[0].reply.is_error);
        assert!(
            outcome.tools[0].reply.content.contains("--allow-risk"),
            "{}",
            outcome.tools[0].reply.content
        );
    }

    #[tokio::test]
    async fn a_panel_denial_is_reported_not_run() {
        let provider = Scripted::new(vec![tool_call("call_1", "echo")]);
        let tools = FakeTool::default();
        let grants = NoGrants;
        let panel = Panel(Decision::Deny);
        let policy = Ceiling { limit: 0 };
        let gate = Gate::new(&policy, &grants, Some(&panel));
        let outcome = run_turn(&provider, &tools, &gate, &request())
            .await
            .unwrap();
        assert_eq!(tools.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(outcome.tools[0].reply.content.contains("do not retry"));
    }

    #[tokio::test]
    async fn every_batch_is_pulled_until_done() {
        let provider = Scripted::new(vec![
            vec![Chunk {
                kind: ChunkKind::Text,
                text: "a".to_string(),
            }],
            text("b"),
        ]);
        let tools = FakeTool::default();
        let grants = NoGrants;
        let outcome = run_turn(&provider, &tools, &gate(&grants, None), &request())
            .await
            .unwrap();
        assert_eq!(outcome.text, "ab");
    }

    #[tokio::test]
    async fn a_malformed_call_stops_the_turn() {
        let provider = Scripted::new(vec![vec![
            Chunk {
                kind: ChunkKind::ToolCall,
                text: "not json".to_string(),
            },
            Chunk {
                kind: ChunkKind::Done,
                text: String::new(),
            },
        ]]);
        let tools = FakeTool::default();
        let grants = NoGrants;
        let error = run_turn(&provider, &tools, &gate(&grants, None), &request())
            .await
            .unwrap_err();
        assert!(error.contains("not JSON"), "{error}");
    }

    #[tokio::test]
    async fn a_provider_error_is_returned() {
        struct Broken;
        impl ProviderPort for Broken {
            fn models(&self, _base_url: &str) -> Vec<crate::ports::provider::ModelInfo> {
                Vec::new()
            }
            fn start<'a>(
                &'a self,
                _request: &'a ProviderRequest,
            ) -> crate::ports::provider::StartFuture<'a> {
                Box::pin(async move { Err("connection refused".to_string()) })
            }
        }
        let tools = FakeTool::default();
        let grants = NoGrants;
        let error = run_turn(&Broken, &tools, &gate(&grants, None), &request())
            .await
            .unwrap_err();
        assert_eq!(error, "connection refused");
    }
}
