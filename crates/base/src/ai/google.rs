//! Google Generative AI provider (streaming).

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

/// Streams assistant responses from `{base_url}/models/{model}:streamGenerateContent`.
pub struct GoogleProvider {
    client: Client,
    /// Re-fetches `api_key` when the endpoint rejects it, when
    /// `api_key_command` is configured.
    refresh: Option<crate::credentials::SharedKey>,
}

impl GoogleProvider {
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

impl Provider for GoogleProvider {
    fn name(&self) -> &'static str {
        "google-generative-ai"
    }

    fn stream(
        &self,
        model: &Model,
        request: ChatRequest<'_>,
    ) -> impl Future<Output = Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>>> + Send + 'static
    {
        let body = build_request_body(model, &request);
        let client = self.client.clone();
        let base_url = model.base_url.trim_end_matches('/').to_string();
        let model_id = model.id.clone();
        let refresh = self.refresh.clone();
        let model_key = model.api_key.clone();
        async move {
            let url = format!("{base_url}/models/{model_id}:streamGenerateContent?alt=sse");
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
    let response = send_request(client, url, key, body).await?;
    let mut decoder = GoogleDecoder::default();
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
                .header("x-goog-api-key", &current)
                .json(&body)
        })
        .await;
        let error = match result {
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        // Google answers a bad key with 400 `API_KEY_INVALID`, which
        // `is_auth_failure` recognizes; a plain 400 about the request must
        // still fail on the first attempt.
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

fn build_request_body(model: &Model, request: &ChatRequest<'_>) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    for message in request.messages {
        match message {
            Message::System { .. } => {}
            Message::User {
                content, images, ..
            } => {
                let mut parts = vec![json!({ "text": content })];
                for image in images {
                    parts.push(json!({
                        "inlineData": {
                            "mimeType": image.mime_type,
                            "data": image.data,
                        },
                    }));
                }
                contents.push(json!({ "role": "user", "parts": parts }));
            }
            Message::Assistant(assistant) => {
                let mut parts = Vec::new();
                for content in &assistant.content {
                    match content {
                        Content::Text(text) => parts.push(json!({ "text": text })),
                        // Thinking parts need signatures to replay; skip them.
                        Content::Thinking(_) => {}
                        Content::ToolCall(call) => parts.push(json!({
                            "functionCall": {
                                "name": call.name,
                                "args": call.arguments,
                            },
                        })),
                    }
                }
                if !parts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": parts }));
                }
            }
            Message::ToolResult {
                tool_name,
                content,
                images,
                is_error,
                ..
            } => {
                let mut parts = vec![json!({
                    "functionResponse": {
                        "name": tool_name,
                        "response": { "result": content, "isError": is_error },
                    },
                })];
                for image in images {
                    parts.push(json!({
                        "inlineData": {
                            "mimeType": image.mime_type,
                            "data": image.data,
                        },
                    }));
                }
                let appended = contents.last_mut().is_some_and(|last| {
                    if last.get("role").and_then(Value::as_str) != Some("user") {
                        return false;
                    }
                    match last.get_mut("parts").and_then(Value::as_array_mut) {
                        Some(existing) => {
                            existing.extend(parts.clone());
                            true
                        }
                        None => false,
                    }
                });
                if !appended {
                    contents.push(json!({ "role": "user", "parts": parts }));
                }
            }
        }
    }

    let mut body = json!({ "contents": contents });
    if !request.system_prompt.is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": request.system_prompt }] });
    }
    if !request.tools.is_empty() {
        let declarations: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
    }

    let mut generation = json!({});
    if let Some(max_tokens) = model.max_tokens {
        generation["maxOutputTokens"] = json!(max_tokens);
    }
    if let Some(temperature) = model.temperature {
        generation["temperature"] = json!(temperature);
    }
    if let Some(thinking) = model.thinking.as_deref() {
        // `models.json` may tune a level for one model; the table below is the
        // fallback, so behaviour for every shipped model stays as it was.
        let budget = crate::models::ModelCatalog::global()
            .thinking_budget_override(&model.id, thinking)
            .or(match thinking {
                "off" => Some(0),
                "minimal" => Some(512),
                "low" => Some(2_048),
                "medium" => Some(8_192),
                "high" | "xhigh" | "max" => Some(24_576),
                _ => None,
            });
        if let Some(budget) = budget {
            generation["thinkingConfig"] = json!({ "thinkingBudget": budget });
        }
    }
    if generation.as_object().is_some_and(|object| !object.is_empty()) {
        body["generationConfig"] = generation;
    }
    body
}

#[derive(Default)]
struct GoogleDecoder {
    tool_calls: usize,
    stop_reason: Option<StopReason>,
    usage: Usage,
    finished: bool,
    errored: bool,
}

impl GoogleDecoder {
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
        let stop_reason = match self.stop_reason {
            Some(reason) => reason,
            None if self.tool_calls > 0 => StopReason::ToolUse,
            None => {
                self.errored = true;
                return vec![AssistantEvent::Error {
                    message: "the response stream ended before completion".to_string(),
                }];
            }
        };
        vec![AssistantEvent::Done {
            stop_reason,
            usage: self.usage,
        }]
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
        if let Some(usage) = value.get("usageMetadata") {
            self.usage = parse_usage(usage);
        }
        let Some(candidate) = value
            .get("candidates")
            .and_then(|candidates| candidates.get(0))
        else {
            return events;
        };
        if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
            self.stop_reason = Some(map_stop_reason(reason));
        }
        let Some(parts) = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
        else {
            return events;
        };
        for part in parts {
            if part.get("thought").and_then(Value::as_bool).unwrap_or(false) {
                if let Some(text) = part.get("text").and_then(Value::as_str)
                    && !text.is_empty() {
                        events.push(AssistantEvent::ThinkingDelta {
                            delta: text.to_string(),
                        });
                    }
                continue;
            }
            if let Some(text) = part.get("text").and_then(Value::as_str)
                && !text.is_empty() {
                    events.push(AssistantEvent::TextDelta {
                        delta: text.to_string(),
                    });
                }
            if let Some(call) = part.get("functionCall") {
                let name = call
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let arguments = call.get("args").cloned().unwrap_or_else(|| json!({}));
                let index = self.tool_calls;
                self.tool_calls += 1;
                let id = format!("call_{index}");
                events.push(AssistantEvent::ToolCallStart {
                    index,
                    id,
                    name,
                });
                events.push(AssistantEvent::ToolCallEnd {
                    index,
                    arguments: arguments.to_string(),
                });
            }
        }
        events
    }
}

fn parse_usage(value: &Value) -> Usage {
    let count = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_u64)
            .unwrap_or_default()
    };
    Usage {
        input: count("promptTokenCount"),
        output: count("candidatesTokenCount"),
        cache_read: count("cachedContentTokenCount"),
        cache_write: 0,
    }
}

fn map_stop_reason(reason: &str) -> StopReason {
    match reason {
        "MAX_TOKENS" => StopReason::Length,
        // STOP, SAFETY, RECITATION, and unknown values end normally.
        _ => StopReason::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::types::{AssistantMessage, ToolCall};

    fn decode(lines: &[&str]) -> Vec<AssistantEvent> {
        let mut decoder = GoogleDecoder::default();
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
            r#"data: {"candidates":[{"content":{"parts":[{"text":"Hello"}],"role":"model"}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"text":"!"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":2,"cachedContentTokenCount":1}}"#,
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
                    input: 4,
                    output: 2,
                    cache_read: 1,
                    cache_write: 0,
                },
            })
        );
    }

    #[test]
    fn decodes_function_calls() {
        let events = decode(&[
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"read","args":{"path":"a.txt"}}}],"role":"model"},"finishReason":"STOP"}]}"#,
        ]);
        assert_eq!(
            events[0],
            AssistantEvent::ToolCallStart {
                index: 0,
                id: "call_0".to_string(),
                name: "read".to_string(),
            }
        );
        assert_eq!(
            events[1],
            AssistantEvent::ToolCallEnd {
                index: 0,
                arguments: r#"{"path":"a.txt"}"#.to_string(),
            }
        );
        assert!(matches!(
            events.last(),
            Some(AssistantEvent::Done {
                stop_reason: StopReason::Stop,
                ..
            })
        ));
    }

    #[test]
    fn reports_errors() {
        let events = decode(&[r#"data: {"error":{"message":"quota exceeded"}}"#]);
        assert_eq!(
            events,
            vec![AssistantEvent::Error {
                message: "quota exceeded".to_string()
            }]
        );
    }

    #[test]
    fn converts_transcript_to_gemini_contents() {
        let messages = vec![
            Message::User {
                content: "hi".to_string(),
                images: vec![],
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
                provider: "google-generative-ai".to_string(),
                model: "gemini-2.5-pro".to_string(),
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
            system_prompt: "sys",
            messages: &messages,
            tools: &tools,
        };
        let model = Model {
            id: "gemini-2.5-pro".to_string(),
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "sys");
        let contents = body["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[1]["parts"][1]["functionCall"]["name"], "read");
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["name"],
            "read"
        );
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
            id: "gemini-2.5-pro".to_string(),
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        assert_eq!(body["contents"].as_array().unwrap().len(), 1);
    }
}

#[cfg(test)]
mod tool_image_tests {
    use super::*;
    use crate::ai::types::Image;

    #[test]
    fn tool_results_carry_inline_images() {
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
            id: "gemini-2.5-pro".to_string(),
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            api_key: "key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        let parts = body["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["functionResponse"]["name"], "read");
        assert_eq!(parts[1]["inlineData"]["mimeType"], "image/png");
    }
}
