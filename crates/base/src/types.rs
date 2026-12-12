//! Core message, tool, and usage types shared by the providers, the agent loop
//! and the session log (camelCase on the wire, content blocks, `toolResult`).

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::Error as _;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

/// One block of an assistant message.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Text(String),
    Thinking(String),
    ToolCall(ToolCall),
}

/// Base64 image data attached to a user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub data: String,
    pub mime_type: String,
}

/// A tool invocation requested by the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    /// Set when the model's arguments text was not a valid JSON object;
    /// `arguments` is `{}` then and the call fails instead of running.
    pub arguments_error: Option<String>,
}

/// A message in the conversation transcript.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    System {
        content: String,
        timestamp: i64,
    },
    User {
        content: String,
        images: Vec<Image>,
        timestamp: i64,
    },
    Assistant(AssistantMessage),
    ToolResult {
        tool_call_id: String,
        tool_name: String,
        content: String,
        images: Vec<Image>,
        is_error: bool,
        timestamp: i64,
    },
}

/// A complete assistant response.
#[derive(Debug, Clone, PartialEq)]
pub struct AssistantMessage {
    pub content: Vec<Content>,
    pub provider: String,
    pub model: String,
    pub usage: Usage,
    pub stop_reason: StopReason,
    pub error_message: Option<String>,
    pub timestamp: i64,
}

impl AssistantMessage {
    /// Concatenated text blocks of this message.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|content| match content {
                Content::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Tool calls in the order the model emitted them.
    pub fn tool_calls(&self) -> Vec<ToolCall> {
        self.content
            .iter()
            .filter_map(|content| match content {
                Content::ToolCall(call) => Some(call.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Token accounting reported by the provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Usage {
    /// Input, output, and cache tokens added up.
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    /// Token counts formatted for one line of CLI output.
    pub fn summary(&self) -> String {
        let mut parts = vec![format!("in {} / out {}", self.input, self.output)];
        if self.cache_read > 0 {
            parts.push(format!("cache read {}", self.cache_read));
        }
        if self.cache_write > 0 {
            parts.push(format!("cache write {}", self.cache_write));
        }
        parts.join(", ")
    }
}

/// Why an assistant response ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Pending,
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
}

impl StopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::Pending => "pending",
            StopReason::Stop => "stop",
            StopReason::Length => "length",
            StopReason::ToolUse => "toolUse",
            StopReason::Error => "error",
            StopReason::Aborted => "aborted",
        }
    }

    fn from_str(value: &str) -> Self {
        match value {
            "length" => StopReason::Length,
            "toolUse" => StopReason::ToolUse,
            "error" => StopReason::Error,
            "aborted" => StopReason::Aborted,
            "pending" => StopReason::Pending,
            _ => StopReason::Stop,
        }
    }
}

/// A tool declaration sent to the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    /// Short one-line summary for the system prompt. Providers only use
    /// name/description/parameters; this field never reaches the wire.
    pub brief: Option<String>,
    pub description: String,
    pub parameters: Value,
}

/// An LLM endpoint and its request defaults.
#[derive(Clone)]
pub struct Model {
    pub id: String,
    pub base_url: String,
    pub api_key: String,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub thinking: Option<String>,
}

impl fmt::Debug for Model {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Model")
            .field("id", &self.id)
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("max_tokens", &self.max_tokens)
            .field("temperature", &self.temperature)
            .field("thinking", &self.thinking)
            .finish()
    }
}

/// Current time in Unix milliseconds, the timestamp unit used by every message.
pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

impl Serialize for Content {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Content::Text(text) => {
                map.serialize_entry("type", "text")?;
                map.serialize_entry("text", text)?;
            }
            Content::Thinking(thinking) => {
                map.serialize_entry("type", "thinking")?;
                map.serialize_entry("thinking", thinking)?;
            }
            Content::ToolCall(call) => {
                map.serialize_entry("type", "toolCall")?;
                map.serialize_entry("id", &call.id)?;
                map.serialize_entry("name", &call.name)?;
                map.serialize_entry("arguments", &call.arguments)?;
                if let Some(error) = &call.arguments_error {
                    map.serialize_entry("argumentsError", error)?;
                }
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Content {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        content_from_value(&value).map_err(D::Error::custom)
    }
}

fn content_from_value(value: &Value) -> Result<Content, String> {
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or("content block has no type")?;
    match kind {
        "text" => Ok(Content::Text(string_field(value, "text"))),
        "thinking" => Ok(Content::Thinking(string_field(value, "thinking"))),
        "toolCall" => Ok(Content::ToolCall(ToolCall {
            id: string_field(value, "id"),
            name: string_field(value, "name"),
            arguments: value.get("arguments").cloned().unwrap_or(Value::Null),
            arguments_error: value
                .get("argumentsError")
                .and_then(Value::as_str)
                .map(str::to_string),
        })),
        other => Err(format!("unsupported content block type: {other}")),
    }
}

impl Serialize for Usage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        json!({
            "input": self.input,
            "output": self.output,
            "cacheRead": self.cache_read,
            "cacheWrite": self.cache_write,
            "totalTokens": self.total(),
            "cost": { "input": 0.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0, "total": 0.0 },
        })
        .serialize(serializer)
    }
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            Message::System { content, timestamp } => {
                map.serialize_entry("role", "system")?;
                map.serialize_entry("content", content)?;
                map.serialize_entry("timestamp", timestamp)?;
            }
            Message::User {
                content,
                images,
                timestamp,
            } => {
                map.serialize_entry("role", "user")?;
                if images.is_empty() {
                    map.serialize_entry("content", content)?;
                } else {
                    let mut blocks = vec![json!({ "type": "text", "text": content })];
                    for image in images {
                        blocks.push(json!({
                            "type": "image",
                            "data": image.data,
                            "mimeType": image.mime_type,
                        }));
                    }
                    map.serialize_entry("content", &blocks)?;
                }
                map.serialize_entry("timestamp", timestamp)?;
            }
            Message::Assistant(assistant) => {
                map.serialize_entry("role", "assistant")?;
                map.serialize_entry("content", &assistant.content)?;
                // pi records the provider API; wind-pi records its protocol name here.
                map.serialize_entry("api", &assistant.provider)?;
                map.serialize_entry("provider", &assistant.provider)?;
                map.serialize_entry("model", &assistant.model)?;
                map.serialize_entry("usage", &assistant.usage)?;
                map.serialize_entry("stopReason", assistant.stop_reason.as_str())?;
                if let Some(error) = &assistant.error_message {
                    map.serialize_entry("errorMessage", error)?;
                }
                map.serialize_entry("timestamp", &assistant.timestamp)?;
            }
            Message::ToolResult {
                tool_call_id,
                tool_name,
                content,
                images,
                is_error,
                timestamp,
            } => {
                map.serialize_entry("role", "toolResult")?;
                map.serialize_entry("toolCallId", tool_call_id)?;
                map.serialize_entry("toolName", tool_name)?;
                let mut blocks = vec![json!({ "type": "text", "text": content })];
                for image in images {
                    blocks.push(json!({
                        "type": "image",
                        "data": image.data,
                        "mimeType": image.mime_type,
                    }));
                }
                map.serialize_entry("content", &blocks)?;
                map.serialize_entry("isError", is_error)?;
                map.serialize_entry("timestamp", timestamp)?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        message_from_value(&value).map_err(D::Error::custom)
    }
}

fn message_from_value(value: &Value) -> Result<Message, String> {
    let role = value
        .get("role")
        .and_then(Value::as_str)
        .ok_or("message has no role")?;
    match role {
        "system" => Ok(Message::System {
            content: text_content(value.get("content")),
            timestamp: timestamp_field(value),
        }),
        "user" => {
            let (content, images) = user_content(value.get("content"));
            Ok(Message::User {
                content,
                images,
                timestamp: timestamp_field(value),
            })
        }
        "assistant" => {
            let content = value
                .get("content")
                .and_then(Value::as_array)
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|block| content_from_value(block).ok())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok(Message::Assistant(AssistantMessage {
                content,
                provider: string_field(value, "provider"),
                model: string_field(value, "model"),
                usage: usage_from_value(value.get("usage")),
                stop_reason: StopReason::from_str(
                    value
                        .get("stopReason")
                        .and_then(Value::as_str)
                        .unwrap_or("stop"),
                ),
                error_message: value
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                timestamp: timestamp_field(value),
            }))
        }
        "toolResult" => {
            let (content, images) = user_content(value.get("content"));
            Ok(Message::ToolResult {
                tool_call_id: string_field(value, "toolCallId"),
                tool_name: string_field(value, "toolName"),
                content,
                images,
                is_error: value
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                timestamp: timestamp_field(value),
            })
        }
        other => Err(format!("unsupported message role: {other}")),
    }
}

fn text_content(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| {
                if block.get("type").and_then(Value::as_str) == Some("text") {
                    block.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn usage_from_value(value: Option<&Value>) -> Usage {
    let value = value.unwrap_or(&Value::Null);
    Usage {
        input: count_field(value, "input"),
        output: count_field(value, "output"),
        cache_read: count_field(value, "cacheRead"),
        cache_write: count_field(value, "cacheWrite"),
    }
}

fn string_field(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn count_field(value: &Value, name: &str) -> u64 {
    value.get(name).and_then(Value::as_u64).unwrap_or_default()
}

fn timestamp_field(value: &Value) -> i64 {
    value
        .get("timestamp")
        .and_then(Value::as_i64)
        .unwrap_or_default()
}

fn user_content(value: Option<&Value>) -> (String, Vec<Image>) {
    match value {
        Some(Value::String(text)) => (text.clone(), Vec::new()),
        Some(Value::Array(blocks)) => {
            let mut content = Vec::new();
            let mut images = Vec::new();
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => content.push(
                        block
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    ),
                    Some("image") => {
                        let data = block
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if !data.is_empty() {
                            images.push(Image {
                                data: data.to_string(),
                                mime_type: block
                                    .get("mimeType")
                                    .and_then(Value::as_str)
                                    .unwrap_or("image/png")
                                    .to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            (content.join("\n"), images)
        }
        _ => (String::new(), Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_messages_in_pi_format() {
        let messages = vec![
            Message::System {
                content: "rules".to_string(),
                timestamp: 1,
            },
            Message::User {
                content: "hi".to_string(),
                images: Vec::new(),
                timestamp: 2,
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
                provider: "openai-completions".to_string(),
                model: "test-model".to_string(),
                usage: Usage {
                    input: 10,
                    output: 5,
                    cache_read: 2,
                    cache_write: 0,
                },
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 3,
            }),
            Message::ToolResult {
                tool_call_id: "call_1".to_string(),
                tool_name: "read".to_string(),
                content: "body".to_string(),
                images: Vec::new(),
                is_error: false,
                timestamp: 4,
            },
        ];
        for message in messages {
            let text = serde_json::to_string(&message).unwrap();
            let back: Message = serde_json::from_str(&text).unwrap();
            assert_eq!(back, message, "round trip failed for {text}");
        }
    }

    #[test]
    fn serializes_pi_field_names() {
        let message = Message::ToolResult {
            tool_call_id: "c".to_string(),
            tool_name: "read".to_string(),
            content: "body".to_string(),
            images: Vec::new(),
            is_error: true,
            timestamp: 4,
        };
        let value = serde_json::to_value(&message).unwrap();
        assert_eq!(value["role"], "toolResult");
        assert_eq!(value["toolCallId"], "c");
        assert_eq!(value["toolName"], "read");
        assert_eq!(value["isError"], true);
        assert_eq!(value["content"][0]["type"], "text");
    }

    #[test]
    fn deserializes_pi_content_blocks_and_usage() {
        let json = r#"{
            "role": "assistant",
            "content": [
                { "type": "text", "text": "hello" },
                { "type": "toolCall", "id": "c1", "name": "bash", "arguments": {"command": "ls"} }
            ],
            "api": "anthropic-messages",
            "provider": "anthropic",
            "model": "claude",
            "usage": {"input": 3, "output": 4, "cacheRead": 5, "cacheWrite": 0, "totalTokens": 12, "cost": {"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},
            "stopReason": "toolUse",
            "timestamp": 42
        }"#;
        let message: Message = serde_json::from_str(json).unwrap();
        let Message::Assistant(assistant) = message else {
            panic!("expected an assistant message");
        };
        assert_eq!(assistant.text(), "hello");
        assert_eq!(assistant.usage.input, 3);
        assert_eq!(assistant.stop_reason, StopReason::ToolUse);
        assert_eq!(assistant.tool_calls()[0].name, "bash");
    }

    #[test]
    fn accepts_block_content_for_user_messages() {
        let json = r#"{"role":"user","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}],"timestamp":1}"#;
        let message: Message = serde_json::from_str(json).unwrap();
        assert_eq!(
            message,
            Message::User {
                content: "a\nb".to_string(),
                images: Vec::new(),
                timestamp: 1
            }
        );
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;

    #[test]
    fn round_trips_user_images() {
        let message = Message::User {
            content: "see this".to_string(),
            images: vec![Image {
                data: "aGk=".to_string(),
                mime_type: "image/png".to_string(),
            }],
            timestamp: 1,
        };
        let text = serde_json::to_string(&message).unwrap();
        assert!(text.contains(r#""type":"image""#));
        assert!(text.contains(r#""mimeType":"image/png""#));
        let back: Message = serde_json::from_str(&text).unwrap();
        assert_eq!(back, message);
    }
}
