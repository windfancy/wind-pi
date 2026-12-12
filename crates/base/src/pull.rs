//! The `provider` face over the push-based [`Provider`] trait.
//!
//! Built-in providers stream through an mpsc channel; the port is pull-based
//! and asynchronous. The adapter borrows the provider for the duration of one
//! start, so no runtime, thread or `'static` bound is needed, and every event
//! keeps its shape (tool-call deltas, stop reason, usage) in the chunk text.

use serde_json::json;

use crate::event::AssistantEvent;
use crate::provider::{ChatRequest, Provider};
use crate::types::{Message, Model, StopReason, ToolSpec, Usage};
use wind_pi_kern::ports::provider::{
    ChunkKind, ChunkStream, ModelInfo, NextFuture, ProviderPort, ProviderRequest, StartFuture,
};

/// Exposes one built-in provider through the pull-based `provider` face.
pub struct PullProvider<'a, P: Provider> {
    provider: &'a P,
    model: Model,
}

impl<'a, P: Provider> PullProvider<'a, P> {
    pub fn new(provider: &'a P, model: Model) -> Self {
        Self { provider, model }
    }
}

impl<P: Provider> ProviderPort for PullProvider<'_, P> {
    fn models(&self, _base_url: &str) -> Vec<ModelInfo> {
        vec![ModelInfo {
            id: self.model.id.clone(),
            context_window: 0,
        }]
    }

    fn respond<'a>(
        &'a self,
        request: &'a ProviderRequest,
    ) -> wind_pi_kern::ports::provider::RespondFuture<'a> {
        Box::pin(async move {
            let mut stream = self.start(request).await?;
            let mut chunks = Vec::new();
            loop {
                let batch = stream.next(64).await;
                if batch.is_empty() {
                    break;
                }
                chunks.extend(batch);
            }
            stream.close();
            Ok(chunks)
        })
    }

    fn start<'a>(&'a self, request: &'a ProviderRequest) -> StartFuture<'a> {
        Box::pin(async move {
            let messages: Vec<Message> = serde_json::from_str(&request.messages)
                .map_err(|error| format!("messages are not a JSON array: {error}"))?;
            let tools = parse_tools(&request.tools);
            let chat = ChatRequest {
                system_prompt: &request.system_prompt,
                messages: &messages,
                tools: &tools,
            };
            let events = self
                .provider
                .stream(&self.model, chat)
                .await
                .map_err(|error| error.to_string())?;
            Ok(Box::new(EventStream { events }) as Box<dyn ChunkStream>)
        })
    }
}

/// The pull side of the adapter: one async batch at a time.
struct EventStream {
    events: tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>,
}

impl ChunkStream for EventStream {
    fn next<'a>(&'a mut self, max: usize) -> NextFuture<'a> {
        Box::pin(async move {
            let mut batch = Vec::new();
            while batch.len() < max.max(1) {
                let Some(event) = self.events.recv().await else {
                    break;
                };
                let chunk = encode(event);
                let done = chunk.kind == ChunkKind::Done;
                batch.push(chunk);
                if done {
                    break;
                }
            }
            batch
        })
    }

    fn close(&mut self) {}
}

/// Decodes one chunk back to the event the loop consumes.
pub fn decode(chunk: wind_pi_kern::ports::provider::Chunk) -> Option<AssistantEvent> {
    match chunk.kind {
        ChunkKind::Text => Some(AssistantEvent::TextDelta { delta: chunk.text }),
        ChunkKind::Thinking => Some(AssistantEvent::ThinkingDelta { delta: chunk.text }),
        ChunkKind::Done => match decode_done(&chunk.text) {
            Some((stop_reason, usage)) => Some(AssistantEvent::Done { stop_reason, usage }),
            None => {
                let message = serde_json::from_str::<serde_json::Value>(&chunk.text)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("error")
                            .and_then(|error| error.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| chunk.text.clone());
                Some(AssistantEvent::Error { message })
            }
        },
        ChunkKind::ToolCall => {
            let value: serde_json::Value = serde_json::from_str(&chunk.text).ok()?;
            let index = value.get("index")?.as_u64()? as usize;
            match value.get("event")?.as_str()? {
                "start" => Some(AssistantEvent::ToolCallStart {
                    index,
                    id: value.get("id")?.as_str()?.to_string(),
                    name: value.get("name")?.as_str()?.to_string(),
                }),
                "delta" => Some(AssistantEvent::ToolCallDelta {
                    index,
                    delta: value.get("delta")?.as_str()?.to_string(),
                }),
                "end" => Some(AssistantEvent::ToolCallEnd {
                    index,
                    arguments: value.get("arguments")?.as_str()?.to_string(),
                }),
                _ => None,
            }
        }
    }
}

/// Encodes one provider event; the chunk text carries the full shape.
fn encode(event: AssistantEvent) -> wind_pi_kern::ports::provider::Chunk {
    let (kind, text) = match event {
        AssistantEvent::TextDelta { delta } => (ChunkKind::Text, delta),
        AssistantEvent::ThinkingDelta { delta } => (ChunkKind::Thinking, delta),
        AssistantEvent::ToolCallStart { index, id, name } => (
            ChunkKind::ToolCall,
            json!({ "event": "start", "index": index, "id": id, "name": name }).to_string(),
        ),
        AssistantEvent::ToolCallDelta { index, delta } => (
            ChunkKind::ToolCall,
            json!({ "event": "delta", "index": index, "delta": delta }).to_string(),
        ),
        AssistantEvent::ToolCallEnd { index, arguments } => (
            ChunkKind::ToolCall,
            json!({ "event": "end", "index": index, "arguments": arguments }).to_string(),
        ),
        AssistantEvent::Done { stop_reason, usage } => (
            ChunkKind::Done,
            json!({
                "stop_reason": stop_reason.as_str(),
                "usage": usage_json(usage),
            })
            .to_string(),
        ),
        AssistantEvent::Error { message } => {
            (ChunkKind::Done, json!({ "error": message }).to_string())
        }
    };
    wind_pi_kern::ports::provider::Chunk { kind, text }
}

fn usage_json(usage: Usage) -> serde_json::Value {
    json!({
        "input": usage.input,
        "output": usage.output,
        "cache_read": usage.cache_read,
        "cache_write": usage.cache_write,
    })
}

/// Decodes a `Done` chunk back to its stop reason and usage.
pub fn decode_done(text: &str) -> Option<(StopReason, Usage)> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let stop_reason = match value.get("stop_reason")?.as_str()? {
        "pending" => StopReason::Pending,
        "stop" => StopReason::Stop,
        "length" => StopReason::Length,
        "toolUse" | "tool_use" => StopReason::ToolUse,
        "error" => StopReason::Error,
        "aborted" => StopReason::Aborted,
        _ => return None,
    };
    let usage = value.get("usage")?;
    Some((
        stop_reason,
        Usage {
            input: usage.get("input")?.as_u64()?,
            output: usage.get("output")?.as_u64()?,
            cache_read: usage.get("cache_read")?.as_u64()?,
            cache_write: usage.get("cache_write")?.as_u64()?,
        },
    ))
}

/// Parses the port's tool list back into the provider's tool specs.
fn parse_tools(text: &str) -> Vec<ToolSpec> {
    let Ok(values) = serde_json::from_str::<Vec<serde_json::Value>>(text) else {
        return Vec::new();
    };
    values
        .into_iter()
        .filter_map(|value| {
            let name = value.get("id")?.as_str()?.to_string();
            let parameters = value
                .get("parameters")
                .and_then(serde_json::Value::as_str)
                .and_then(|parameters| serde_json::from_str(parameters).ok())
                .unwrap_or_else(|| json!({ "type": "object" }));
            Some(ToolSpec {
                name,
                brief: value
                    .get("brief")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                description: value
                    .get("description")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                parameters,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio::sync::mpsc::unbounded_channel;

    struct Fake {
        events: Vec<AssistantEvent>,
        error: Option<String>,
    }

    impl Provider for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn stream(
            &self,
            _model: &Model,
            _request: ChatRequest<'_>,
        ) -> impl std::future::Future<Output = anyhow::Result<UnboundedReceiver<AssistantEvent>>>
        + Send
        + 'static {
            let events = self.events.clone();
            let error = self.error.clone();
            async move {
                if let Some(error) = error {
                    return Err(anyhow::anyhow!(error));
                }
                let (sender, receiver) = unbounded_channel();
                for event in events {
                    let _ = sender.send(event);
                }
                Ok(receiver)
            }
        }
    }

    fn model() -> Model {
        Model {
            id: "test-model".to_string(),
            base_url: "http://localhost".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        }
    }

    fn request() -> ProviderRequest {
        ProviderRequest {
            model: "test-model".to_string(),
            system_prompt: "be brief".to_string(),
            messages: "[]".to_string(),
            tools: "[]".to_string(),
        }
    }

    async fn pull(events: Vec<AssistantEvent>) -> Box<dyn ChunkStream> {
        let provider = Fake {
            events,
            error: None,
        };
        PullProvider::new(&provider, model())
            .start(&request())
            .await
            .expect("start")
    }

    #[tokio::test]
    async fn text_and_thinking_arrive_as_chunks() {
        let mut stream = pull(vec![
            AssistantEvent::TextDelta {
                delta: "hello".to_string(),
            },
            AssistantEvent::ThinkingDelta {
                delta: "hmm".to_string(),
            },
            AssistantEvent::Done {
                stop_reason: StopReason::Stop,
                usage: Usage {
                    input: 3,
                    output: 4,
                    cache_read: 0,
                    cache_write: 0,
                },
            },
        ])
        .await;
        let mut chunks = Vec::new();
        loop {
            let batch = stream.next(16).await;
            if batch.is_empty() {
                break;
            }
            chunks.extend(batch);
        }
        assert_eq!(chunks[0].kind, ChunkKind::Text);
        assert_eq!(chunks[0].text, "hello");
        assert_eq!(chunks[1].kind, ChunkKind::Thinking);
        let (stop, usage) = decode_done(&chunks[2].text).expect("done json");
        assert_eq!(stop, StopReason::Stop);
        assert_eq!(usage.input, 3);
        assert_eq!(
            decode(chunks[0].clone()),
            Some(AssistantEvent::TextDelta {
                delta: "hello".to_string()
            })
        );
    }

    #[tokio::test]
    async fn a_tool_call_keeps_its_deltas() {
        let mut stream = pull(vec![
            AssistantEvent::ToolCallStart {
                index: 0,
                id: "call_1".to_string(),
                name: "read".to_string(),
            },
            AssistantEvent::ToolCallDelta {
                index: 0,
                delta: "{\"path\":".to_string(),
            },
            AssistantEvent::ToolCallEnd {
                index: 0,
                arguments: "{\"path\":\"a\"}".to_string(),
            },
            AssistantEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: Usage::default(),
            },
        ])
        .await;
        let chunks = stream.next(16).await;
        assert!(chunks[0].text.contains("\"event\":\"start\""));
        assert!(chunks[1].text.contains("\"event\":\"delta\""));
        assert!(chunks[2].text.contains("\"event\":\"end\""));
        assert_eq!(
            decode(chunks[2].clone()),
            Some(AssistantEvent::ToolCallEnd {
                index: 0,
                arguments: "{\"path\":\"a\"}".to_string()
            })
        );
    }

    #[tokio::test]
    async fn a_provider_error_becomes_an_error_event() {
        let provider = Fake {
            events: Vec::new(),
            error: Some("connection refused".to_string()),
        };
        let error = PullProvider::new(&provider, model())
            .start(&request())
            .await
            .err()
            .expect("start fails");
        assert_eq!(error, "connection refused");
    }
}
