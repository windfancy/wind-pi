//! Amazon Bedrock Converse provider (streaming, SigV4-signed).

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use hmac::{Hmac, Mac};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::ai::ChatRequest;
use crate::ai::Provider;
use crate::ai::event::AssistantEvent;
use crate::ai::openai::format_error_body;
use crate::ai::sse;
use crate::ai::types::{Content, Image, Message, Model, StopReason, Usage, now_millis};

const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const SERVICE: &str = "bedrock";

type HmacSha256 = Hmac<Sha256>;

/// AWS credentials read from the standard environment variables.
#[derive(Debug, Clone)]
pub(crate) struct AwsCredentials {
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
}

impl AwsCredentials {
    fn from_env() -> Result<Self> {
        let access_key = std::env::var("AWS_ACCESS_KEY_ID").ok();
        let secret_key = std::env::var("AWS_SECRET_ACCESS_KEY").ok();
        let (Some(access_key), Some(secret_key)) = (access_key, secret_key) else {
            bail!(
                "Bedrock requires AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (and optionally \
                 AWS_SESSION_TOKEN/AWS_REGION)"
            );
        };
        Ok(Self {
            access_key,
            secret_key,
            session_token: std::env::var("AWS_SESSION_TOKEN").ok(),
        })
    }
}

/// Streams responses from `{endpoint}/model/{modelId}/converse-stream`.
pub struct BedrockProvider {
    client: Client,
    endpoint: String,
    region: String,
    credentials: AwsCredentials,
}

impl BedrockProvider {
    pub fn new(base_url: &str) -> Result<Self> {
        let credentials = AwsCredentials::from_env()?;
        let region = std::env::var("AWS_REGION")
            .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
            .unwrap_or_else(|_| "us-east-1".to_string());
        let endpoint = if base_url.contains("bedrock") {
            base_url.trim_end_matches('/').to_string()
        } else {
            format!("https://bedrock-runtime.{region}.amazonaws.com")
        };
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .context("failed to create the HTTP client")?;
        Ok(Self {
            client,
            endpoint,
            region,
            credentials,
        })
    }
}

impl Provider for BedrockProvider {
    fn name(&self) -> &'static str {
        "bedrock-converse-stream"
    }

    fn stream(
        &self,
        model: &Model,
        request: ChatRequest<'_>,
    ) -> impl Future<Output = Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>>> + Send + 'static
    {
        let body = build_request_body(model, &request);
        let client = self.client.clone();
        let endpoint = self.endpoint.clone();
        let region = self.region.clone();
        let credentials = self.credentials.clone();
        let model_id = model.id.clone();
        async move {
            let (sender, receiver) = unbounded_channel();
            tokio::spawn(async move {
                let url = format!("{endpoint}/model/{model_id}/converse-stream");
                if let Err(error) =
                    pump(&client, &url, &region, &credentials, body, &sender).await
                {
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
    region: &str,
    credentials: &AwsCredentials,
    body: Value,
    sender: &UnboundedSender<AssistantEvent>,
) -> Result<()> {
    let response = send_request(client, url, region, credentials, body).await?;
    let mut decoder = EventStreamDecoder::default();
    let mut parser = ConverseParser::default();
    let mut open = true;
    sse::read_chunks(response, STREAM_IDLE_TIMEOUT, |chunk| {
        for (event_type, payload) in decoder.push(chunk) {
            if !send_all(sender, parser.handle(&event_type, &payload)) {
                open = false;
                return false;
            }
        }
        true
    })
    .await?;
    if open {
        send_all(sender, parser.finish());
    }
    Ok(())
}

async fn send_request(
    client: &Client,
    url: &str,
    region: &str,
    credentials: &AwsCredentials,
    body: Value,
) -> Result<reqwest::Response> {
    let payload = serde_json::to_vec(&body).context("could not encode the request body")?;
    let mut transient_retry = false;
    loop {
        let amz_date = amz_now();
        let headers = sign_request(SigningRequest {
            method: "POST",
            url,
            region,
            service: SERVICE,
            payload: &payload,
            credentials,
            amz_date: &amz_date,
            extra_headers: &[("content-type", "application/json")],
        });
        let mut request = client.post(url).body(payload.clone());
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request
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

fn build_request_body(model: &Model, request: &ChatRequest<'_>) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for message in request.messages {
        match message {
            Message::System { .. } => {}
            Message::User {
                content, images, ..
            } => {
                let mut blocks = vec![json!({ "text": content })];
                for image in images {
                    if let Some(block) = image_block(image) {
                        blocks.push(block);
                    }
                }
                messages.push(json!({ "role": "user", "content": blocks }));
            }
            Message::Assistant(assistant) => {
                let mut blocks = Vec::new();
                for content in &assistant.content {
                    match content {
                        Content::Text(text) => blocks.push(json!({ "text": text })),
                        Content::Thinking(_) => {}
                        Content::ToolCall(call) => blocks.push(json!({
                            "toolUse": {
                                "toolUseId": call.id,
                                "name": call.name,
                                "input": call.arguments,
                            },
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
                let mut blocks = vec![json!({ "text": content })];
                for image in images {
                    if let Some(block) = image_block(image) {
                        blocks.push(block);
                    }
                }
                let block = json!({
                    "toolResult": {
                        "toolUseId": tool_call_id,
                        "content": blocks,
                        "status": if *is_error { "error" } else { "success" },
                    },
                });
                let appended = messages.last_mut().is_some_and(|last| {
                    if last.get("role").and_then(Value::as_str) != Some("user") {
                        return false;
                    }
                    match last.get_mut("content").and_then(Value::as_array_mut) {
                        Some(existing) => {
                            existing.push(block.clone());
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

    let mut body = json!({ "messages": messages });
    if !request.system_prompt.is_empty() {
        body["system"] = json!([{ "text": request.system_prompt }]);
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "toolSpec": {
                        "name": tool.name,
                        "description": tool.description,
                        "inputSchema": { "json": tool.parameters },
                    },
                })
            })
            .collect();
        body["toolConfig"] = json!({ "tools": tools });
    }
    let mut inference = json!({});
    if let Some(max_tokens) = model.max_tokens {
        inference["maxTokens"] = json!(max_tokens);
    }
    if let Some(temperature) = model.temperature {
        inference["temperature"] = json!(temperature);
    }
    if inference.as_object().is_some_and(|object| !object.is_empty()) {
        body["inferenceConfig"] = inference;
    }
    body
}

fn image_block(image: &Image) -> Option<Value> {
    let format = match image.mime_type.as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpeg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => return None,
    };
    Some(json!({
        "image": {
            "format": format,
            "source": { "bytes": image.data },
        },
    }))
}

/// Decodes AWS Event Stream frames (`:event-type` + JSON payload).
#[derive(Default)]
struct EventStreamDecoder {
    buffer: Vec<u8>,
}

impl EventStreamDecoder {
    fn push(&mut self, chunk: &[u8]) -> Vec<(String, Vec<u8>)> {
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();
        loop {
            if self.buffer.len() < 12 {
                break;
            }
            let total = u32::from_be_bytes(self.buffer[0..4].try_into().expect("4 bytes")) as usize;
            if !(16..=16 * 1024 * 1024).contains(&total) {
                self.buffer.clear();
                break;
            }
            if self.buffer.len() < total {
                break;
            }
            let headers_len =
                u32::from_be_bytes(self.buffer[4..8].try_into().expect("4 bytes")) as usize;
            let frame: Vec<u8> = self.buffer.drain(..total).collect();
            if headers_len > frame.len().saturating_sub(16) {
                continue;
            }
            let headers = &frame[12..12 + headers_len];
            let payload = &frame[12 + headers_len..total - 4];
            if let Some(event_type) = header_string(headers, ":event-type") {
                frames.push((event_type, payload.to_vec()));
            }
        }
        frames
    }
}

fn header_string(headers: &[u8], wanted: &str) -> Option<String> {
    let mut position = 0;
    while position < headers.len() {
        let name_len = *headers.get(position)? as usize;
        position += 1;
        let name = std::str::from_utf8(headers.get(position..position + name_len)?).ok()?;
        position += name_len;
        let value_type = *headers.get(position)?;
        position += 1;
        let value = match value_type {
            0 => Some("true".to_string()),
            1 => Some("false".to_string()),
            2 => {
                position += 1;
                None
            }
            3 => {
                position += 2;
                None
            }
            4 => {
                position += 4;
                None
            }
            5 => {
                position += 8;
                None
            }
            6 => {
                let len = u16::from_be_bytes([
                    *headers.get(position)?,
                    *headers.get(position + 1)?,
                ]) as usize;
                position += 2 + len;
                None
            }
            7 => {
                let len = u16::from_be_bytes([
                    *headers.get(position)?,
                    *headers.get(position + 1)?,
                ]) as usize;
                position += 2;
                let text =
                    std::str::from_utf8(headers.get(position..position + len)?).ok()?.to_string();
                position += len;
                Some(text)
            }
            8 => {
                position += 8;
                None
            }
            9 => {
                position += 16;
                None
            }
            _ => return None,
        };
        if name == wanted {
            return value;
        }
    }
    None
}

struct PendingTool {
    arguments: String,
}

/// Decodes Converse stream events into provider events.
#[derive(Default)]
struct ConverseParser {
    tools: HashMap<usize, PendingTool>,
    stop_reason: Option<StopReason>,
    usage: Usage,
    finished: bool,
    errored: bool,
}

impl ConverseParser {
    fn handle(&mut self, event_type: &str, payload: &[u8]) -> Vec<AssistantEvent> {
        if self.finished || self.errored {
            return Vec::new();
        }
        let value: Value = match serde_json::from_slice(payload) {
            Ok(value) => value,
            Err(_) => return Vec::new(),
        };
        let mut events = Vec::new();
        match event_type {
            "messageStart" => {}
            "contentBlockStart" => {
                let index = block_index(&value);
                if let Some(tool) = value.pointer("/start/toolUse") {
                    let id = string_of(tool, "toolUseId");
                    let name = string_of(tool, "name");
                    self.tools.insert(
                        index,
                        PendingTool {
                            arguments: String::new(),
                        },
                    );
                    events.push(AssistantEvent::ToolCallStart { index, id, name });
                }
            }
            "contentBlockDelta" => {
                let index = block_index(&value);
                let delta = value.get("delta").cloned().unwrap_or(Value::Null);
                if let Some(text) = delta.get("text").and_then(Value::as_str)
                    && !text.is_empty() {
                        events.push(AssistantEvent::TextDelta {
                            delta: text.to_string(),
                        });
                    }
                if let Some(text) = delta
                    .pointer("/reasoningContent/text")
                    .and_then(Value::as_str)
                    && !text.is_empty() {
                        events.push(AssistantEvent::ThinkingDelta {
                            delta: text.to_string(),
                        });
                    }
                if let Some(input) = delta.pointer("/toolUse/input").and_then(Value::as_str) {
                    if let Some(tool) = self.tools.get_mut(&index) {
                        tool.arguments.push_str(input);
                    }
                    events.push(AssistantEvent::ToolCallDelta {
                        index,
                        delta: input.to_string(),
                    });
                }
            }
            "contentBlockStop" => {
                let index = block_index(&value);
                if let Some(tool) = self.tools.remove(&index) {
                    events.push(AssistantEvent::ToolCallEnd {
                        index,
                        arguments: if tool.arguments.trim().is_empty() {
                            "{}".to_string()
                        } else {
                            tool.arguments
                        },
                    });
                }
            }
            "messageStop" => {
                self.stop_reason = Some(map_stop_reason(
                    value.get("stopReason").and_then(Value::as_str).unwrap_or_default(),
                ));
            }
            "metadata" => {
                if let Some(usage) = value.get("usage") {
                    self.usage = parse_usage(usage);
                }
            }
            other => {
                // Exception events carry a message payload.
                if let Some(message) = value.get("message").and_then(Value::as_str) {
                    self.errored = true;
                    events.push(AssistantEvent::Error {
                        message: format!("{other}: {message}"),
                    });
                }
            }
        }
        events
    }

    fn finish(&mut self) -> Vec<AssistantEvent> {
        if self.finished || self.errored {
            return Vec::new();
        }
        self.finished = true;
        let mut events = Vec::new();
        let mut indices: Vec<usize> = self.tools.keys().copied().collect();
        indices.sort_unstable();
        let mut had_tool = false;
        for index in indices {
            if let Some(tool) = self.tools.remove(&index) {
                had_tool = true;
                events.push(AssistantEvent::ToolCallEnd {
                    index,
                    arguments: if tool.arguments.trim().is_empty() {
                        "{}".to_string()
                    } else {
                        tool.arguments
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
}

fn block_index(value: &Value) -> usize {
    value
        .get("contentBlockIndex")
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
    let count = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_u64)
            .unwrap_or_default()
    };
    Usage {
        input: count("inputTokens"),
        output: count("outputTokens"),
        cache_read: count("cacheReadInputTokens"),
        cache_write: count("cacheWriteInputTokens"),
    }
}

fn map_stop_reason(reason: &str) -> StopReason {
    match reason {
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::Length,
        _ => StopReason::Stop,
    }
}

/// The fields needed to sign one request.
struct SigningRequest<'a> {
    method: &'a str,
    url: &'a str,
    region: &'a str,
    service: &'a str,
    payload: &'a [u8],
    credentials: &'a AwsCredentials,
    amz_date: &'a str,
    extra_headers: &'a [(&'a str, &'a str)],
}

/// Signs one request with AWS Signature Version 4.
fn sign_request(request: SigningRequest<'_>) -> Vec<(String, String)> {
    let SigningRequest {
        method,
        url,
        region,
        service,
        payload,
        credentials,
        amz_date,
        extra_headers,
    } = request;
    let (host, canonical_uri, canonical_query) = split_url(url);
    let date = amz_date.get(..8).unwrap_or(amz_date);

    let mut headers: Vec<(String, String)> = vec![
        ("host".to_string(), host),
        ("x-amz-date".to_string(), amz_date.to_string()),
    ];
    for (name, value) in extra_headers {
        headers.push((name.to_ascii_lowercase(), (*value).to_string()));
    }
    if let Some(token) = &credentials.session_token {
        headers.push(("x-amz-security-token".to_string(), token.clone()));
    }
    headers.sort_by(|left, right| left.0.cmp(&right.0));

    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();
    let signed_headers: String = headers
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let payload_hash = hex::encode(Sha256::digest(payload));
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    );

    let key_date = hmac_sha256(
        format!("AWS4{}", credentials.secret_key).as_bytes(),
        date.as_bytes(),
    );
    let key_region = hmac_sha256(&key_date, region.as_bytes());
    let key_service = hmac_sha256(&key_region, service.as_bytes());
    let key_signing = hmac_sha256(&key_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&key_signing, string_to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        credentials.access_key
    );
    headers.push(("authorization".to_string(), authorization));
    headers
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn split_url(url: &str) -> (String, String, String) {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let uri = if path.is_empty() {
        "/".to_string()
    } else {
        format!("/{path}")
    };
    (host.to_string(), uri, query.to_string())
}

fn amz_now() -> String {
    format_amz(now_millis())
}

fn format_amz(milliseconds: i64) -> String {
    let seconds = milliseconds.div_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        seconds_of_day / 3600,
        (seconds_of_day % 3600) / 60,
        seconds_of_day % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> AwsCredentials {
        AwsCredentials {
            access_key: "AKIDEXAMPLE".to_string(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_string(),
            session_token: None,
        }
    }

    #[test]
    fn signs_the_aws_get_vanilla_vector() {
        let headers = sign_request(SigningRequest {
            method: "GET",
            url: "https://example.amazonaws.com/",
            region: "us-east-1",
            service: "service",
            payload: b"",
            credentials: &credentials(),
            amz_date: "20150830T123600Z",
            extra_headers: &[],
        });
        let authorization = headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .map(|(_, value)| value.clone())
            .unwrap();
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
             SignedHeaders=host;x-amz-date, \
             Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    fn frame(event_type: &str, payload: &[u8]) -> Vec<u8> {
        let name = b":event-type";
        let mut headers = Vec::new();
        headers.push(name.len() as u8);
        headers.extend_from_slice(name);
        headers.push(7); // string
        headers.extend_from_slice(&(event_type.len() as u16).to_be_bytes());
        headers.extend_from_slice(event_type.as_bytes());

        let total = 12 + headers.len() + payload.len() + 4;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&(total as u32).to_be_bytes());
        out.extend_from_slice(&(headers.len() as u32).to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes()); // prelude CRC (not validated)
        out.extend_from_slice(&headers);
        out.extend_from_slice(payload);
        out.extend_from_slice(&0u32.to_be_bytes()); // message CRC (not validated)
        out
    }

    #[test]
    fn decodes_event_stream_frames() {
        let mut decoder = EventStreamDecoder::default();
        let frames = decoder.push(&frame("messageStart", br#"{"role":"assistant"}"#));
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, "messageStart");

        // A frame split across two chunks is buffered.
        let split = frame("contentBlockDelta", br#"{"contentBlockIndex":0,"delta":{"text":"Hi"}}"#);
        let (first, second) = split.split_at(10);
        assert!(decoder.push(first).is_empty());
        let frames = decoder.push(second);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, "contentBlockDelta");
    }

    #[test]
    fn decodes_text_tools_and_usage() {
        let mut parser = ConverseParser::default();
        let mut events = Vec::new();
        for (event_type, payload) in [
            ("messageStart", br#"{"role":"assistant"}"#.as_slice()),
            ("contentBlockStart", br#"{"contentBlockIndex":0,"start":{"toolUse":{"toolUseId":"call_1","name":"read"}}}"#.as_slice()),
            ("contentBlockDelta", br#"{"contentBlockIndex":0,"delta":{"toolUse":{"input":"{\"path\":"}}}"#.as_slice()),
            ("contentBlockDelta", br#"{"contentBlockIndex":0,"delta":{"toolUse":{"input":"\"a.txt\"}"}}}"#.as_slice()),
            ("contentBlockStop", br#"{"contentBlockIndex":0}"#.as_slice()),
            ("messageStop", br#"{"stopReason":"tool_use"}"#.as_slice()),
            ("metadata", br#"{"usage":{"inputTokens":7,"outputTokens":3,"cacheReadInputTokens":1}}"#.as_slice()),
        ] {
            events.extend(parser.handle(event_type, payload));
        }
        events.extend(parser.finish());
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
        assert_eq!(
            events.last(),
            Some(&AssistantEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: Usage {
                    input: 7,
                    output: 3,
                    cache_read: 1,
                    cache_write: 0,
                },
            })
        );
    }

    #[test]
    fn converts_transcript_to_converse_messages() {
        use crate::ai::types::{AssistantMessage, ToolCall};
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
                provider: "bedrock-converse-stream".to_string(),
                model: "anthropic.claude".to_string(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 0,
            }),
            Message::ToolResult {
                tool_call_id: "call_1".to_string(),
                tool_name: "read".to_string(),
                content: "body".to_string(),
                images: vec![],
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
            id: "anthropic.claude".to_string(),
            base_url: "https://bedrock-runtime.us-east-1.amazonaws.com".to_string(),
            api_key: "unused".to_string(),
            max_tokens: Some(512),
            temperature: None,
            thinking: None,
        };
        let body = build_request_body(&model, &request);
        assert_eq!(body["system"][0]["text"], "sys");
        assert_eq!(body["inferenceConfig"]["maxTokens"], 512);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[1]["content"][1]["toolUse"]["name"], "read");
        assert_eq!(messages[2]["content"][0]["toolResult"]["status"], "success");
    }
}
