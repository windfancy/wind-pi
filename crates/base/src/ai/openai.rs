//! OpenAI Chat Completions provider. Works with any OpenAI-compatible endpoint.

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
use crate::ai::retry;
use crate::ai::sse;
use crate::ai::types::{Content, Message, Model, StopReason, Usage};

/// A stream that produces no bytes for this long is treated as dead.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// Streams assistant responses from a `{base_url}/chat/completions` endpoint.
pub struct OpenAiProvider {
    client: Client,
    /// Re-fetches `api_key` when the endpoint rejects it, when
    /// `api_key_command` is configured.
    refresh: Option<crate::credentials::SharedKey>,
}

impl OpenAiProvider {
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

impl Provider for OpenAiProvider {
    fn name(&self) -> &'static str {
        "openai-completions"
    }

    fn stream(
        &self,
        model: &Model,
        request: ChatRequest<'_>,
    ) -> impl Future<Output = Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>>>
    + Send
    + 'static {
        // Build the wire body while the transcript is borrowed; the task below
        // then owns only plain data.
        let body = build_request_body(model, &request);
        let client = self.client.clone();
        let url = format!("{}/chat/completions", model.base_url.trim_end_matches('/'));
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

/// Sends the request and forwards decoded events until the stream ends.
async fn pump(
    client: &Client,
    url: &str,
    key: &mut crate::credentials::RequestKey<'_>,
    body: Value,
    sender: &UnboundedSender<AssistantEvent>,
) -> Result<()> {
    let response = send_request(client, url, key, &body).await?;

    let mut decoder = StreamDecoder::default();
    let mut open = true;
    sse::read_lines(response, STREAM_IDLE_TIMEOUT, |line| {
        open = send_all(sender, decoder.feed(line));
        open
    })
    .await?;
    if open {
        send_all(sender, decoder.finish_stream());
    }
    Ok(())
}

/// Posts the request, retrying once for compatibility errors and then following
/// the shared transient-failure policy, and once more with a fresh credential
/// when the endpoint rejects the key.
async fn send_request(
    client: &Client,
    url: &str,
    key: &mut crate::credentials::RequestKey<'_>,
    body: &Value,
) -> Result<reqwest::Response> {
    let mut refreshed = false;
    loop {
        let error = match send_request_once(client, url, key.current(), body).await {
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        // One refetch per request: if the helper hands back the same rejected
        // key, another attempt would only repeat the same 401.
        if refreshed || !retry::is_auth_failure(&error.to_string()) || !key.refresh().await? {
            return Err(error);
        }
        refreshed = true;
    }
}

/// One request: compatibility downgrade plus the transient-failure policy.
async fn send_request_once(
    client: &Client,
    url: &str,
    api_key: &str,
    body: &Value,
) -> Result<reqwest::Response> {
    let mut body = body.clone();
    let mut compatibility_retry = false;
    let mut attempt = 0u32;
    loop {
        let response =
            match retry::send_once(|| client.post(url).bearer_auth(api_key).json(&body)).await {
                Ok(response) => response,
                Err(error) => {
                    // A connection failure or a silent endpoint is worth another
                    // attempt; the body (if any) never arrived, so nothing is lost.
                    if attempt + 1 < retry::MAX_ATTEMPTS {
                        tokio::time::sleep(retry::delay(attempt, None)).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(error);
                }
            };
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let retry_after = retry::retry_after_of(&response);
        let text = response.text().await.unwrap_or_default();

        if !compatibility_retry
            && status == StatusCode::BAD_REQUEST
            && is_compatibility_error(&text)
        {
            compatibility_retry = true;
            body = compatibility_body(&body);
            continue;
        }
        if retry::is_transient(status) && attempt + 1 < retry::MAX_ATTEMPTS {
            tokio::time::sleep(retry::delay(attempt, retry_after.as_deref())).await;
            attempt += 1;
            continue;
        }
        bail!(
            "model endpoint returned HTTP {status}: {}",
            format_error_body(&text)
        );
    }
}

/// Forwards events, stopping quietly when the consumer hung up.
fn send_all(sender: &UnboundedSender<AssistantEvent>, events: Vec<AssistantEvent>) -> bool {
    for event in events {
        if sender.send(event).is_err() {
            return false;
        }
    }
    true
}

/// Builds the Chat Completions request body for one agent turn.
fn build_request_body(model: &Model, request: &ChatRequest<'_>) -> Value {
    let send_reasoning = supports_reasoning(model);
    let mut messages = vec![json!({ "role": "system", "content": request.system_prompt })];
    messages.extend(
        request
            .messages
            .iter()
            .flat_map(|message| openai_message(message, send_reasoning)),
    );

    let mut body = json!({
        "model": model.id,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    },
                })
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }
    if let Some(max_tokens) = model.max_tokens {
        body["max_completion_tokens"] = json!(max_tokens);
    }
    if let Some(temperature) = model.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(thinking) = model.thinking.as_deref() {
        let effort = match thinking {
            "minimal" => Some("minimal"),
            "low" => Some("low"),
            "medium" => Some("medium"),
            "high" | "xhigh" | "max" => Some("high"),
            _ => None,
        };
        if let Some(effort) = effort {
            body["reasoning_effort"] = json!(effort);
        }
    }
    body
}

/// DeepSeek-style endpoints require the previous turn's reasoning text back.
fn supports_reasoning(model: &Model) -> bool {
    let id = model.id.to_ascii_lowercase();
    let base_url = model.base_url.to_ascii_lowercase();
    base_url.contains("deepseek") || id.contains("deepseek") || id.contains("reasoner")
}

/// Converts one transcript message to wire messages. Tool results with images
/// also produce a following user message, because the `tool` role cannot carry
/// images.
fn openai_message(message: &Message, send_reasoning: bool) -> Vec<Value> {
    match message {
        Message::System { .. } => Vec::new(),
        Message::User {
            content, images, ..
        } => {
            if images.is_empty() {
                vec![json!({ "role": "user", "content": content })]
            } else {
                let mut blocks = vec![json!({ "type": "text", "text": content })];
                for image in images {
                    blocks.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{};base64,{}", image.mime_type, image.data),
                        },
                    }));
                }
                vec![json!({ "role": "user", "content": blocks })]
            }
        }
        Message::Assistant(assistant) => {
            let text = assistant.text();
            let thinking = if send_reasoning {
                assistant
                    .content
                    .iter()
                    .filter_map(|content| match content {
                        Content::Thinking(thinking) => Some(thinking.as_str()),
                        _ => None,
                    })
                    .collect::<String>()
            } else {
                String::new()
            };
            let calls: Vec<Value> = assistant
                .tool_calls()
                .iter()
                .map(|call| {
                    json!({
                        "id": call.id,
                        "type": "function",
                        "function": {
                            "name": call.name,
                            "arguments": call.arguments.to_string(),
                        },
                    })
                })
                .collect();
            if text.is_empty() && calls.is_empty() && thinking.is_empty() {
                return Vec::new();
            }
            let mut wire = json!({
                "role": "assistant",
                "content": if text.is_empty() { Value::Null } else { json!(text) },
            });
            if !thinking.is_empty() {
                wire["reasoning_content"] = json!(thinking);
            }
            if !calls.is_empty() {
                wire["tool_calls"] = Value::Array(calls);
            }
            vec![wire]
        }
        Message::ToolResult {
            tool_call_id,
            tool_name,
            content,
            images,
            ..
        } => {
            let mut messages = vec![json!({
                "role": "tool",
                "tool_call_id": tool_call_id,
                "content": content,
            })];
            if !images.is_empty() {
                let mut blocks = vec![json!({
                    "type": "text",
                    "text": format!("[image returned by {tool_name}]"),
                })];
                for image in images {
                    blocks.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{};base64,{}", image.mime_type, image.data),
                        },
                    }));
                }
                messages.push(json!({ "role": "user", "content": blocks }));
            }
            messages
        }
    }
}

/// Whether a 400 is likely about request fields the endpoint does not support.
fn is_compatibility_error(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "unrecognized",
        "unknown",
        "unsupported",
        "max_completion_tokens",
        "stream_options",
        "reasoning_content",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Builds the widest-compatibility variant of a request body.
fn compatibility_body(body: &Value) -> Value {
    let mut body = body.clone();
    if let Some(object) = body.as_object_mut() {
        if let Some(max_tokens) = object.remove("max_completion_tokens") {
            object.insert("max_tokens".to_string(), max_tokens);
        }
        object.remove("stream_options");
    }
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            if let Some(object) = message.as_object_mut() {
                object.remove("reasoning_content");
            }
        }
    }
    body
}

/// Shows the provider's error message instead of the whole JSON envelope.
pub(crate) fn format_error_body(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body)
        && let Some(message) = value.pointer("/error/message").and_then(Value::as_str)
    {
        return clamp_text(message, 2000);
    }
    clamp_text(body, 2000)
}

/// Incrementally decodes an SSE stream into provider events.
#[derive(Default)]
struct StreamDecoder {
    tool_calls: HashMap<usize, PendingToolCall>,
    finish_reason: Option<String>,
    usage: Usage,
    errored: bool,
    finished: bool,
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
    announced: bool,
}

impl StreamDecoder {
    /// Decodes one complete SSE line.
    fn feed(&mut self, line: &str) -> Vec<AssistantEvent> {
        if self.finished || self.errored {
            return Vec::new();
        }
        let Some(payload) = line.strip_prefix("data:") else {
            return Vec::new();
        };
        let payload = payload.trim();
        if payload.is_empty() {
            return Vec::new();
        }
        if payload == "[DONE]" {
            return self.finish();
        }
        match serde_json::from_str::<Value>(payload) {
            Ok(value) => self.handle(&value),
            Err(_) => Vec::new(),
        }
    }

    /// Ends a stream that stopped without `[DONE]`. A stream with neither a
    /// finish reason nor tool calls was cut off, so it becomes an error.
    fn finish_stream(&mut self) -> Vec<AssistantEvent> {
        if self.finished || self.errored {
            return Vec::new();
        }
        if self.finish_reason.is_none() && self.tool_calls.is_empty() {
            self.errored = true;
            return vec![AssistantEvent::Error {
                message: "the response stream ended before completion".to_string(),
            }];
        }
        self.finish()
    }

    /// Emits the remaining tool calls and the terminal `Done` event once.
    fn finish(&mut self) -> Vec<AssistantEvent> {
        if self.finished || self.errored {
            return Vec::new();
        }
        self.finished = true;

        let mut events = Vec::new();
        let mut indices: Vec<usize> = self.tool_calls.keys().copied().collect();
        indices.sort_unstable();
        for index in indices {
            let Some(pending) = self.tool_calls.get_mut(&index) else {
                continue;
            };
            if pending.name.is_empty() {
                continue;
            }
            if pending.id.is_empty() {
                pending.id = format!("call_{index}");
            }
            if !pending.announced {
                events.push(AssistantEvent::ToolCallStart {
                    index,
                    id: pending.id.clone(),
                    name: pending.name.clone(),
                });
            }
            events.push(AssistantEvent::ToolCallEnd {
                index,
                arguments: pending.arguments.clone(),
            });
        }

        let stop_reason = match self.finish_reason.as_deref() {
            Some("length") => StopReason::Length,
            Some(_) if !self.tool_calls.is_empty() => StopReason::ToolUse,
            Some(_) => StopReason::Stop,
            None if !self.tool_calls.is_empty() => StopReason::ToolUse,
            None => StopReason::Stop,
        };
        events.push(AssistantEvent::Done {
            stop_reason,
            usage: self.usage,
        });
        events
    }

    fn handle(&mut self, value: &Value) -> Vec<AssistantEvent> {
        let mut events = Vec::new();

        if let Some(error) = value.get("error") {
            self.errored = true;
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown provider error");
            events.push(AssistantEvent::Error {
                message: message.to_string(),
            });
            return events;
        }

        if let Some(usage) = value.get("usage").filter(|usage| !usage.is_null()) {
            self.usage = parse_usage(usage);
        }

        let Some(choice) = value.get("choices").and_then(|choices| choices.get(0)) else {
            return events;
        };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_string());
        }
        let Some(delta) = choice.get("delta") else {
            return events;
        };

        if let Some(text) = delta.get("content").and_then(Value::as_str)
            && !text.is_empty()
        {
            events.push(AssistantEvent::TextDelta {
                delta: text.to_string(),
            });
        }
        if let Some(thinking) = delta.get("reasoning_content").and_then(Value::as_str)
            && !thinking.is_empty()
        {
            events.push(AssistantEvent::ThinkingDelta {
                delta: thinking.to_string(),
            });
        }

        let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) else {
            return events;
        };
        for call in calls {
            let index = call
                .get("index")
                .and_then(Value::as_u64)
                .unwrap_or_default() as usize;
            let pending = self.tool_calls.entry(index).or_default();
            if let Some(id) = call.get("id").and_then(Value::as_str)
                && !id.is_empty()
            {
                pending.id = id.to_string();
            }
            let mut argument_delta = None;
            if let Some(function) = call.get("function") {
                if let Some(name) = function.get("name").and_then(Value::as_str) {
                    pending.name.push_str(name);
                }
                argument_delta = function
                    .get("arguments")
                    .and_then(Value::as_str)
                    .filter(|arguments| !arguments.is_empty())
                    .map(str::to_string);
            }
            if !pending.announced && !pending.name.is_empty() {
                pending.announced = true;
                events.push(AssistantEvent::ToolCallStart {
                    index,
                    id: pending.id.clone(),
                    name: pending.name.clone(),
                });
            }
            if let Some(delta) = argument_delta {
                pending.arguments.push_str(&delta);
                events.push(AssistantEvent::ToolCallDelta { index, delta });
            }
        }
        events
    }
}

fn parse_usage(value: &Value) -> Usage {
    let count = |pointer: &str| {
        value
            .pointer(pointer)
            .and_then(Value::as_u64)
            .unwrap_or_default()
    };
    Usage {
        input: count("/prompt_tokens"),
        output: count("/completion_tokens"),
        cache_read: count("/prompt_tokens_details/cached_tokens"),
        cache_write: 0,
    }
}

/// Keeps error bodies readable: first line plus a size note.
fn clamp_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::types::{AssistantMessage, ToolCall};

    fn decode(lines: &[&str]) -> Vec<AssistantEvent> {
        let mut decoder = StreamDecoder::default();
        let mut events = Vec::new();
        for line in lines {
            events.extend(decoder.feed(line));
        }
        events.extend(decoder.finish_stream());
        events
    }

    fn test_model(base_url: &str, id: &str) -> Model {
        Model {
            id: id.to_string(),
            base_url: base_url.to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        }
    }

    #[test]
    fn decodes_text_and_usage() {
        let events = decode(&[
            r#"data: {"choices":[{"delta":{"content":"Hello"},"finish_reason":null}]}"#,
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":3}}}"#,
            "data: [DONE]",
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
    fn assembles_streamed_tool_call() {
        let events = decode(&[
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read","arguments":"{\"pa"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.txt\"}"}}]},"finish_reason":"tool_calls"}]}"#,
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
    fn extracts_provider_error_messages() {
        assert_eq!(
            format_error_body(r#"{"error":{"message":"unsupported model"}}"#),
            "unsupported model"
        );
        assert_eq!(format_error_body("plain text"), "plain text");
    }

    #[test]
    fn reports_explicit_error() {
        let events = decode(&[r#"data: {"error":{"message":"upstream exploded"}}"#]);
        assert_eq!(
            events,
            vec![AssistantEvent::Error {
                message: "upstream exploded".to_string()
            }]
        );
    }

    #[test]
    fn converts_transcript_to_wire_messages() {
        let messages = vec![
            Message::User {
                content: "hi".to_string(),
                images: Vec::new(),
                timestamp: 0,
            },
            Message::Assistant(AssistantMessage {
                content: vec![
                    Content::Thinking("plan".to_string()),
                    Content::Text("checking".to_string()),
                    Content::ToolCall(ToolCall {
                        id: "call_1".to_string(),
                        name: "read".to_string(),
                        arguments: json!({ "path": "a.txt" }),
                        arguments_error: None,
                    }),
                ],
                provider: "test".to_string(),
                model: "test-model".to_string(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 0,
            }),
            Message::ToolResult {
                tool_call_id: "call_1".to_string(),
                tool_name: "read".to_string(),
                content: "file body".to_string(),
                images: Vec::new(),
                is_error: false,
                timestamp: 0,
            },
        ];
        let tools = vec![];
        let request = ChatRequest {
            system_prompt: "sys",
            messages: &messages,
            tools: &tools,
        };
        let body = build_request_body(
            &test_model("https://api.openai.com/v1", "gpt-4o-mini"),
            &request,
        );
        let wire = body["messages"].as_array().unwrap();
        assert_eq!(wire.len(), 4);
        assert_eq!(wire[0]["role"], "system");
        assert_eq!(wire[2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            wire[2]["tool_calls"][0]["function"]["arguments"],
            r#"{"path":"a.txt"}"#
        );
        assert_eq!(wire[3]["role"], "tool");
        assert!(wire[2].get("reasoning_content").is_none());
    }

    #[test]
    fn replays_reasoning_for_deepseek_style_endpoints() {
        let messages = vec![Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking("plan".to_string()),
                Content::Text("checking".to_string()),
            ],
            provider: "test".to_string(),
            model: "deepseek-reasoner".to_string(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 0,
        })];
        let tools = vec![];
        let request = ChatRequest {
            system_prompt: "sys",
            messages: &messages,
            tools: &tools,
        };
        let body = build_request_body(
            &test_model("https://api.deepseek.com/v1", "deepseek-reasoner"),
            &request,
        );
        assert_eq!(body["messages"][1]["reasoning_content"], "plan");
    }

    #[test]
    fn compatibility_body_removes_unsupported_fields() {
        let body = json!({
            "max_completion_tokens": 128,
            "stream_options": { "include_usage": true },
            "messages": [
                { "role": "assistant", "reasoning_content": "plan", "content": "hi" }
            ]
        });
        let compatible = compatibility_body(&body);
        assert!(compatible.get("max_completion_tokens").is_none());
        assert_eq!(compatible["max_tokens"], 128);
        assert!(compatible.get("stream_options").is_none());
        assert!(compatible["messages"][0].get("reasoning_content").is_none());
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::ai::types::Image;

    #[test]
    fn sends_user_images_as_content_blocks() {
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
            system_prompt: "sys",
            messages: &messages,
            tools: &tools,
        };
        let model = Model {
            id: "gpt-4o".to_string(),
            base_url: "http://localhost".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        assert_eq!(body["messages"][1]["content"][0]["type"], "text");
        assert_eq!(body["messages"][1]["content"][1]["type"], "image_url");
        assert_eq!(
            body["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,aGk="
        );
    }
}

#[cfg(test)]
mod tool_image_tests {
    use super::*;
    use crate::ai::types::Image;

    #[test]
    fn tool_results_with_images_add_a_user_message() {
        let messages = vec![Message::ToolResult {
            tool_call_id: "call_1".to_string(),
            tool_name: "read".to_string(),
            content: "Read image file [image/png]".to_string(),
            images: vec![Image {
                data: "aGk=".to_string(),
                mime_type: "image/png".to_string(),
            }],
            is_error: false,
            timestamp: 0,
        }];
        let tools = vec![];
        let request = ChatRequest {
            system_prompt: "sys",
            messages: &messages,
            tools: &tools,
        };
        let model = Model {
            id: "gpt-4o".to_string(),
            base_url: "http://localhost".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        let wire = body["messages"].as_array().unwrap();
        assert_eq!(wire.len(), 3);
        assert_eq!(wire[1]["role"], "tool");
        assert_eq!(wire[2]["role"], "user");
        assert_eq!(wire[2]["content"][1]["type"], "image_url");
    }
}
