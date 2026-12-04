//! Anthropic Messages API provider (streaming).

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::ai::ChatRequest;
use crate::ai::Provider;
use crate::ai::event::AssistantEvent;
use crate::ai::openai::format_error_body;
use crate::ai::sse;
use crate::ai::types::{Content, Message, Model, StopReason, Usage};

const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 4096;

/// Streams assistant responses from an Anthropic Messages endpoint.
pub struct AnthropicProvider {
    client: Client,
}

impl AnthropicProvider {
    pub fn new() -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .context("failed to create the HTTP client")?;
        Ok(Self { client })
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
    ) -> impl Future<Output = Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>>> + Send + 'static
    {
        let body = build_request_body(model, &request);
        let client = self.client.clone();
        let url = format!("{}/messages", model.base_url.trim_end_matches('/'));
        let api_key = model.api_key.clone();
        async move {
            let (sender, receiver) = unbounded_channel();
            tokio::spawn(async move {
                if let Err(error) = pump(&client, &url, &api_key, body, &sender).await {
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
    api_key: &str,
    body: Value,
    sender: &UnboundedSender<AssistantEvent>,
) -> Result<()> {
    let response = send_request(client, url, api_key, body).await?;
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
    api_key: &str,
    body: Value,
) -> Result<reqwest::Response> {
    let mut transient_retry = false;
    loop {
        let response = client
            .post(url)
            .header("x-api-key", api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&body)
            .send()
            .await
            .context("request to the model endpoint failed")?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.unwrap_or_default();
        if !transient_retry
            && (status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error())
        {
            transient_retry = true;
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        bail!(
            "model endpoint returned HTTP {status}: {}",
            format_error_body(&text)
        );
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
        body["system"] = json!(request.system_prompt);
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
        let budget = match thinking {
            "minimal" => Some(1_024),
            "low" => Some(2_048),
            "medium" => Some(4_096),
            "high" | "xhigh" | "max" => Some(8_192),
            _ => None,
        };
        if let Some(budget) = budget {
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
            let max_tokens = body["max_tokens"].as_u64().unwrap_or(DEFAULT_MAX_TOKENS as u64);
            body["max_tokens"] = json!(max_tokens.max(budget + 1_024));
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
    ToolUse {
        arguments: String,
    },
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
                match block.get("type").and_then(Value::as_str).unwrap_or_default() {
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
                                    && input
                                        .as_object()
                                        .is_some_and(|object| !object.is_empty())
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
                match delta.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "text_delta" => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str)
                            && !text.is_empty() {
                                events.push(AssistantEvent::TextDelta {
                                    delta: text.to_string(),
                                });
                            }
                    }
                    "thinking_delta" => {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str)
                            && !thinking.is_empty() {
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
                if let Some(reason) = value
                    .pointer("/delta/stop_reason")
                    .and_then(Value::as_str)
                {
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
    value.get("index").and_then(Value::as_u64).unwrap_or_default() as usize
}

fn string_of(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn parse_usage(value: &Value) -> Usage {
    let count = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_u64)
            .unwrap_or_default()
    };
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
        assert_eq!(body["system"], "you are a test");
        assert_eq!(body["max_tokens"], DEFAULT_MAX_TOKENS);
        let wire = body["messages"].as_array().unwrap();
        assert_eq!(wire.len(), 3);
        assert_eq!(wire[1]["content"][1]["type"], "tool_use");
        assert_eq!(wire[2]["content"][0]["type"], "tool_result");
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
