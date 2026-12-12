//! Anthropic Messages API provider (streaming).

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::ai::ChatRequest;
use crate::ai::Provider;
use crate::ai::event::AssistantEvent;
use crate::ai::retry;
use crate::ai::sse;
use crate::ai::types::{Content, Message, Model, StopReason, Usage};

const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 4096;

/// Streams assistant responses from an Anthropic Messages endpoint.
pub struct AnthropicProvider {
    client: Client,
    /// Re-fetches `api_key` when the endpoint rejects it, when
    /// `api_key_command` is configured.
    refresh: Option<crate::credentials::SharedKey>,
}

impl AnthropicProvider {
    pub fn new() -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .context("failed to create the HTTP client")?;
        Ok(Self {
            client,
            refresh: None,
        })
    }

    /// Installs the credential refresher for this provider.
    pub fn with_refresh(mut self, refresh: Option<crate::credentials::SharedKey>) -> Self {
        self.refresh = refresh;
        self
    }
}

impl Provider for AnthropicProvider {
    fn name(&self) -> &'static str {
        "anthropic-messages"
    }

    fn stream(
        &self,
        model: &Model,
        request: ChatRequest<'_>,
    ) -> impl Future<Output = Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>>>
    + Send
    + 'static {
        let body = build_request_body(model, &request);
        let client = self.client.clone();
        let url = format!("{}/messages", model.base_url.trim_end_matches('/'));
        let refresh = self.refresh.clone();
        let model_key = model.api_key.clone();
        async move {
            let (sender, receiver) = unbounded_channel();
            tokio::spawn(async move {
                let mut key = crate::credentials::RequestKey::new(refresh.as_deref(), &model_key);
                if let Err(error) = pump(&client, &url, &mut key, body, &sender).await {
                    let _ = sender.send(AssistantEvent::Error {
                        message: format!("{error:#}"),
                    });
                }
            });
            Ok(receiver)
        }
    }
}

async fn pump(
    client: &Client,
    url: &str,
    key: &mut crate::credentials::RequestKey<'_>,
    body: Value,
    sender: &UnboundedSender<AssistantEvent>,
) -> Result<()> {
    let response = match send_request(client, url, key, body.clone()).await {
        Ok(response) => response,
        // A gateway that only speaks the plain form rejects the whole request
        // because of one unknown field. Retry once without cache markers rather
        // than failing a session over an optimisation.
        Err(error) if is_cache_rejection(&error) => {
            send_request(client, url, key, without_cache_markers(body)).await?
        }
        Err(error) => return Err(error),
    };
    let mut decoder = AnthropicDecoder::default();
    let mut open = true;
    sse::read_lines(response, STREAM_IDLE_TIMEOUT, |line| {
        open = send_all(sender, decoder.feed(line));
        open
    })
    .await?;
    if open {
        send_all(sender, decoder.finish());
    }
    Ok(())
}

async fn send_request(
    client: &Client,
    url: &str,
    key: &mut crate::credentials::RequestKey<'_>,
    body: Value,
) -> Result<reqwest::Response> {
    let mut refreshed = false;
    loop {
        let current = key.current().to_string();
        let result = retry::send(|| {
            client
                .post(url)
                .header("x-api-key", &current)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(&body)
        })
        .await;
        let error = match result {
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        if refreshed || !retry::is_auth_failure(&error.to_string()) || !key.refresh().await? {
            return Err(error);
        }
        refreshed = true;
    }
}

fn send_all(sender: &UnboundedSender<AssistantEvent>, events: Vec<AssistantEvent>) -> bool {
    for event in events {
        if sender.send(event).is_err() {
            return false;
        }
    }
    true
}

/// Whether the endpoint rejected the request because of `cache_control`.
///
/// Only a 400 counts: a 401/429/500 has nothing to do with the field, and
/// retrying those without caching would hide the real error.
fn is_cache_rejection(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}").to_ascii_lowercase();
    text.contains("http 400") && text.contains("cache_control")
}

/// The same request with the cache breakpoint removed.
///
/// A single text block collapses back to the plain string form, which is what
/// endpoints predating prompt caching expect; anything else keeps the block
/// list and only loses the marker.
fn without_cache_markers(mut body: Value) -> Value {
    let Some(blocks) = body.get_mut("system").and_then(Value::as_array_mut) else {
        return body;
    };
    let single_text = blocks.len() == 1 && blocks[0].get("type") == Some(&json!("text"));
    if single_text && let Some(text) = blocks[0].get("text").cloned() {
        body["system"] = text;
        return body;
    }
    for block in blocks {
        if let Some(object) = block.as_object_mut() {
            object.remove("cache_control");
        }
    }
    body
}

/// Builds an Anthropic Messages request body.
fn build_request_body(model: &Model, request: &ChatRequest<'_>) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for message in request.messages {
        match message {
            // The prompt is carried by the top-level `system` field.
            Message::System { .. } => {}
            Message::User {
                content, images, ..
            } => {
                let mut blocks = vec![json!({ "type": "text", "text": content })];
                for image in images {
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": image.mime_type,
                            "data": image.data,
                        },
                    }));
                }
                messages.push(json!({ "role": "user", "content": blocks }));
            }
            Message::Assistant(assistant) => {
                let mut blocks = Vec::new();
                for content in &assistant.content {
                    match content {
                        Content::Text(text) => {
                            blocks.push(json!({ "type": "text", "text": text }));
                        }
                        // Thinking blocks need their signature to replay; skip them.
                        Content::Thinking(_) => {}
                        Content::ToolCall(call) => blocks.push(json!({
                            "type": "tool_use",
                            "id": call.id,
                            "name": call.name,
                            "input": call.arguments,
                        })),
                    }
                }
                if !blocks.is_empty() {
                    messages.push(json!({ "role": "assistant", "content": blocks }));
                }
            }
            Message::ToolResult {
                tool_call_id,
                content,
                images,
                is_error,
                ..
            } => {
                let mut blocks = vec![json!({ "type": "text", "text": content })];
                for image in images {
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": image.mime_type,
                            "data": image.data,
                        },
                    }));
                }
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": tool_call_id,
                    "content": blocks,
                    "is_error": is_error,
                });
                // Consecutive tool results belong to one user turn.
                let appended = messages.last_mut().is_some_and(|last| {
                    if last.get("role").and_then(Value::as_str) != Some("user") {
                        return false;
                    }
                    match last.get_mut("content").and_then(Value::as_array_mut) {
                        Some(blocks) => {
                            blocks.push(block.clone());
                            true
                        }
                        None => false,
                    }
                });
                if !appended {
                    messages.push(json!({ "role": "user", "content": [block] }));
                }
            }
        }
    }

    let mut body = json!({
        "model": model.id,
        "max_tokens": model.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        "messages": messages,
        "stream": true,
    });
    if !request.system_prompt.is_empty() {
        // Tools and system are the stable prefix of a session: one breakpoint
        // on the system block caches both of them (the API orders the cacheable
        // prefixes tools → system → messages). The transcript is deliberately
        // left uncached — it changes on every turn.
        body["system"] = json!([{
            "type": "text",
            "text": request.system_prompt,
            "cache_control": { "type": "ephemeral" },
        }]);
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.parameters,
                })
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }
    if let Some(temperature) = model.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(thinking) = model.thinking.as_deref() {
        // `models.json` may tune a level for one model; the table below is the
        // fallback, so behaviour for every shipped model stays as it was.
        let budget = crate::models::ModelCatalog::global()
            .thinking_budget_override(&model.id, thinking)
            .or(match thinking {
                "minimal" => Some(1_024),
                "low" => Some(2_048),
                "medium" => Some(4_096),
                "high" | "xhigh" | "max" => Some(8_192),
                _ => None,
            });
        if let Some(budget) = budget {
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
            let max_tokens = body["max_tokens"]
                .as_u64()
                .unwrap_or(DEFAULT_MAX_TOKENS as u64);
            body["max_tokens"] = json!(max_tokens.max(u64::from(budget) + 1_024));
            // Extended thinking requires the provider default temperature.
            if let Some(object) = body.as_object_mut() {
                object.remove("temperature");
            }
        }
    }
    body
}

/// Incrementally decodes Anthropic SSE events into provider events.
#[derive(Default)]
struct AnthropicDecoder {
    blocks: HashMap<usize, PendingBlock>,
    stop_reason: Option<StopReason>,
    usage: Usage,
    finished: bool,
    errored: bool,
}

enum PendingBlock {
    Text,
    Thinking,
    ToolUse { arguments: String },
}

impl AnthropicDecoder {
    fn feed(&mut self, line: &str) -> Vec<AssistantEvent> {
        if self.finished || self.errored {
            return Vec::new();
        }
        let Some(payload) = line.strip_prefix("data:") else {
            return Vec::new();
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            return Vec::new();
        }
        match serde_json::from_str::<Value>(payload) {
            Ok(value) => self.handle(&value),
            Err(_) => Vec::new(),
        }
    }

    fn finish(&mut self) -> Vec<AssistantEvent> {
        if self.finished || self.errored {
            return Vec::new();
        }
        self.finished = true;

        let mut events = Vec::new();
        let mut indices: Vec<usize> = self.blocks.keys().copied().collect();
        indices.sort_unstable();
        let mut had_tool = false;
        for index in indices {
            let Some(block) = self.blocks.remove(&index) else {
                continue;
            };
            if let PendingBlock::ToolUse { arguments, .. } = block {
                had_tool = true;
                events.push(AssistantEvent::ToolCallEnd {
                    index,
                    arguments: if arguments.trim().is_empty() {
                        "{}".to_string()
                    } else {
                        arguments
                    },
                });
            }
        }

        let stop_reason = match self.stop_reason {
            Some(reason) => reason,
            None if had_tool => StopReason::ToolUse,
            None => {
                self.errored = true;
                return vec![AssistantEvent::Error {
                    message: "the response stream ended before completion".to_string(),
                }];
            }
        };
        events.push(AssistantEvent::Done {
            stop_reason,
            usage: self.usage,
        });
        events
    }

    fn handle(&mut self, value: &Value) -> Vec<AssistantEvent> {
        let mut events = Vec::new();
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "message_start" => {
                if let Some(usage) = value.pointer("/message/usage") {
                    self.usage = parse_usage(usage);
                }
            }
            "content_block_start" => {
                let index = index_of(value);
                let block = value.get("content_block").cloned().unwrap_or(Value::Null);
                match block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text" => {
                        self.blocks.insert(index, PendingBlock::Text);
                    }
                    "thinking" | "redacted_thinking" => {
                        self.blocks.insert(index, PendingBlock::Thinking);
                    }
                    "tool_use" => {
                        let id = string_of(&block, "id");
                        let name = string_of(&block, "name");
                        let arguments = block
                            .get("input")
                            .filter(|input| {
                                !input.is_null()
                                    && input.as_object().is_some_and(|object| !object.is_empty())
                            })
                            .map(Value::to_string)
                            .unwrap_or_default();
                        self.blocks
                            .insert(index, PendingBlock::ToolUse { arguments });
                        events.push(AssistantEvent::ToolCallStart { index, id, name });
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let index = index_of(value);
                let delta = value.get("delta").cloned().unwrap_or(Value::Null);
                match delta
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text_delta" => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            events.push(AssistantEvent::TextDelta {
                                delta: text.to_string(),
                            });
                        }
                    }
                    "thinking_delta" => {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str)
                            && !thinking.is_empty()
                        {
                            events.push(AssistantEvent::ThinkingDelta {
                                delta: thinking.to_string(),
                            });
                        }
                    }
                    "input_json_delta" => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                            if let Some(PendingBlock::ToolUse { arguments, .. }) =
                                self.blocks.get_mut(&index)
                            {
                                arguments.push_str(partial);
                            }
                            events.push(AssistantEvent::ToolCallDelta {
                                index,
                                delta: partial.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = index_of(value);
                if let Some(PendingBlock::ToolUse { arguments, .. }) = self.blocks.remove(&index) {
                    events.push(AssistantEvent::ToolCallEnd {
                        index,
                        arguments: if arguments.trim().is_empty() {
                            "{}".to_string()
                        } else {
                            arguments
                        },
                    });
                }
            }
            "message_delta" => {
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.stop_reason = Some(map_stop_reason(reason));
                }
                if let Some(usage) = value.get("usage") {
                    self.usage.output = usage
                        .get("output_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.usage.output);
                }
            }
            "message_stop" => {
                events.extend(self.finish());
            }
            "error" => {
                self.errored = true;
                let message = value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown provider error");
                events.push(AssistantEvent::Error {
                    message: message.to_string(),
                });
            }
            _ => {}
        }
        events
    }
}

fn index_of(value: &Value) -> usize {
    value
        .get("index")
        .and_then(Value::as_u64)
        .unwrap_or_default() as usize
}

fn string_of(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn parse_usage(value: &Value) -> Usage {
    let count = |name: &str| value.get(name).and_then(Value::as_u64).unwrap_or_default();
    Usage {
        input: count("input_tokens"),
        output: count("output_tokens"),
        cache_read: count("cache_read_input_tokens"),
        cache_write: count("cache_creation_input_tokens"),
    }
}

fn map_stop_reason(reason: &str) -> StopReason {
    match reason {
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::Length,
        _ => StopReason::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::types::ToolSpec;
    use crate::ai::types::{AssistantMessage, ToolCall};

    fn decode(lines: &[&str]) -> Vec<AssistantEvent> {
        let mut decoder = AnthropicDecoder::default();
        let mut events = Vec::new();
        for line in lines {
            events.extend(decoder.feed(line));
        }
        events.extend(decoder.finish());
        events
    }

    #[test]
    fn decodes_text_and_usage() {
        let events = decode(&[
            r#"data: {"type":"message_start","message":{"usage":{"input_tokens":7,"cache_read_input_tokens":3}}}"#,
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
            r#"data: {"type":"content_block_stop","index":0}"#,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
            r#"data: {"type":"message_stop"}"#,
        ]);
        assert_eq!(
            events[0],
            AssistantEvent::TextDelta {
                delta: "Hello".to_string()
            }
        );
        assert_eq!(
            events.last(),
            Some(&AssistantEvent::Done {
                stop_reason: StopReason::Stop,
                usage: Usage {
                    input: 7,
                    output: 2,
                    cache_read: 3,
                    cache_write: 0,
                },
            })
        );
    }

    #[test]
    fn decodes_streamed_tool_use() {
        let events = decode(&[
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call_1","name":"read","input":{}}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"a.txt\"}"}}"#,
            r#"data: {"type":"content_block_stop","index":0}"#,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
            r#"data: {"type":"message_stop"}"#,
        ]);
        assert_eq!(
            events[0],
            AssistantEvent::ToolCallStart {
                index: 0,
                id: "call_1".to_string(),
                name: "read".to_string(),
            }
        );
        assert_eq!(
            events[events.len() - 2],
            AssistantEvent::ToolCallEnd {
                index: 0,
                arguments: r#"{"path":"a.txt"}"#.to_string(),
            }
        );
        assert!(matches!(
            events.last(),
            Some(AssistantEvent::Done {
                stop_reason: StopReason::ToolUse,
                ..
            })
        ));
    }

    #[test]
    fn reports_provider_errors() {
        let events = decode(&[
            r#"data: {"type":"error","error":{"type":"overloaded_error","message":"overloaded"}}"#,
        ]);
        assert_eq!(
            events,
            vec![AssistantEvent::Error {
                message: "overloaded".to_string()
            }]
        );
    }

    #[test]
    fn converts_transcript_to_anthropic_messages() {
        let messages = vec![
            Message::User {
                content: "hi".to_string(),
                images: Vec::new(),
                timestamp: 0,
            },
            Message::Assistant(AssistantMessage {
                content: vec![
                    Content::Text("checking".to_string()),
                    Content::ToolCall(ToolCall {
                        id: "call_1".to_string(),
                        name: "read".to_string(),
                        arguments: json!({ "path": "a.txt" }),
                        arguments_error: None,
                    }),
                ],
                provider: "test".to_string(),
                model: "claude".to_string(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 0,
            }),
            Message::ToolResult {
                tool_call_id: "call_1".to_string(),
                tool_name: "read".to_string(),
                content: "body".to_string(),
                images: Vec::new(),
                is_error: false,
                timestamp: 0,
            },
        ];
        let tools = vec![];
        let request = ChatRequest {
            system_prompt: "you are a test",
            messages: &messages,
            tools: &tools,
        };
        let model = Model {
            id: "claude".to_string(),
            base_url: "https://api.anthropic.com/v1".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        assert_eq!(body["system"][0]["text"], "you are a test");
        assert_eq!(body["system"][0]["type"], "text");
        // One breakpoint on the system block caches tools + system together.
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["max_tokens"], DEFAULT_MAX_TOKENS);
        let wire = body["messages"].as_array().unwrap();
        assert_eq!(wire.len(), 3);
        assert_eq!(wire[1]["content"][1]["type"], "tool_use");
        assert_eq!(wire[2]["content"][0]["type"], "tool_result");
    }

    #[test]
    fn the_cacheable_prefix_is_identical_between_turns() {
        let model = Model {
            id: "claude".to_string(),
            base_url: "https://api.anthropic.com/v1".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let tools = vec![ToolSpec {
            name: "read".to_string(),
            brief: None,
            description: "read a file".to_string(),
            parameters: json!({ "type": "object" }),
        }];
        let first = vec![Message::User {
            content: "one".to_string(),
            images: Vec::new(),
            timestamp: 0,
        }];
        let second = vec![
            first[0].clone(),
            Message::User {
                content: "two".to_string(),
                images: Vec::new(),
                timestamp: 1,
            },
        ];
        let build = |messages: &[Message]| {
            build_request_body(
                &model,
                &ChatRequest {
                    system_prompt: "stable",
                    messages,
                    tools: &tools,
                },
            )
        };
        let a = build(&first);
        let b = build(&second);
        // Anything dynamic inside the cached prefix would silently turn every
        // request into a cache miss.
        assert_eq!(a["system"], b["system"]);
        assert_eq!(a["tools"], b["tools"]);
        assert_ne!(a["messages"], b["messages"], "the transcript still grows");
    }

    #[test]
    fn cache_markers_are_dropped_for_a_plain_endpoint() {
        let body = json!({
            "system": [{ "type": "text", "text": "sys", "cache_control": { "type": "ephemeral" } }],
            "messages": [],
        });
        assert_eq!(without_cache_markers(body)["system"], json!("sys"));
    }

    #[test]
    fn a_400_about_cache_control_is_the_only_one_downgraded() {
        let cache = anyhow::anyhow!(
            "model endpoint returned HTTP 400 Bad Request: unrecognized field cache_control"
        );
        assert!(is_cache_rejection(&cache));
        let auth = anyhow::anyhow!("model endpoint returned HTTP 401 Unauthorized: bad key");
        assert!(!is_cache_rejection(&auth));
        let other = anyhow::anyhow!("model endpoint returned HTTP 400 Bad Request: bad model");
        assert!(!is_cache_rejection(&other));
    }

    #[test]
    fn merges_consecutive_tool_results() {
        let messages = vec![
            Message::ToolResult {
                tool_call_id: "a".to_string(),
                tool_name: "read".to_string(),
                content: "one".to_string(),
                images: Vec::new(),
                is_error: false,
                timestamp: 0,
            },
            Message::ToolResult {
                tool_call_id: "b".to_string(),
                tool_name: "read".to_string(),
                content: "two".to_string(),
                images: Vec::new(),
                is_error: false,
                timestamp: 0,
            },
        ];
        let tools = vec![];
        let request = ChatRequest {
            system_prompt: "",
            messages: &messages,
            tools: &tools,
        };
        let model = Model {
            id: "claude".to_string(),
            base_url: "https://api.anthropic.com/v1".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        let wire = body["messages"].as_array().unwrap();
        assert_eq!(wire.len(), 1);
        assert_eq!(wire[0]["content"].as_array().unwrap().len(), 2);
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::ai::types::Image;

    #[test]
    fn sends_user_images_as_anthropic_blocks() {
        let messages = vec![Message::User {
            content: "see this".to_string(),
            images: vec![Image {
                data: "aGk=".to_string(),
                mime_type: "image/png".to_string(),
            }],
            timestamp: 0,
        }];
        let tools = vec![];
        let request = ChatRequest {
            system_prompt: "",
            messages: &messages,
            tools: &tools,
        };
        let model = Model {
            id: "claude".to_string(),
            base_url: "https://api.anthropic.com/v1".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        let block = &body["messages"][0]["content"][1];
        assert_eq!(block["type"], "image");
        assert_eq!(block["source"]["type"], "base64");
        assert_eq!(block["source"]["media_type"], "image/png");
    }
}

#[cfg(test)]
mod tool_image_tests {
    use super::*;
    use crate::ai::types::Image;

    #[test]
    fn tool_results_carry_image_blocks() {
        let messages = vec![Message::ToolResult {
            tool_call_id: "call_1".to_string(),
            tool_name: "read".to_string(),
            content: "Read image file".to_string(),
            images: vec![Image {
                data: "aGk=".to_string(),
                mime_type: "image/png".to_string(),
            }],
            is_error: false,
            timestamp: 0,
        }];
        let tools = vec![];
        let request = ChatRequest {
            system_prompt: "",
            messages: &messages,
            tools: &tools,
        };
        let model = Model {
            id: "claude".to_string(),
            base_url: "https://api.anthropic.com/v1".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        let blocks = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["type"], "tool_result");
        assert_eq!(blocks[0]["content"][1]["type"], "image");
    }
}
