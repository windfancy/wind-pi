//! What an expired credential does: one refetch, one retry.
//!
//! `api_key_command` exists so a token can come from a vault or a subscription
//! instead of the config file. That is only useful if the token can be replaced
//! when it stops working — otherwise a long-running session needs a restart.
//! This test drives the real provider against a local server: the first request
//! is rejected, and the second one must carry the key the command printed.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wind_pi::ai::ChatRequest;
use wind_pi::ai::Provider;
use wind_pi::ai::event::AssistantEvent;
use wind_pi::ai::openai::OpenAiProvider;
use wind_pi::ai::types::{Message, Model, ToolSpec};
use wind_pi::credentials::RefreshingKey;

async fn read_request(socket: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = socket.read(&mut buffer).await.unwrap();
        if read == 0 {
            return String::from_utf8_lossy(&request).to_string();
        }
        request.extend_from_slice(&buffer[..read]);
        if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..position]).to_string();
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if name.eq_ignore_ascii_case("content-length") {
                        value.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            if request.len() >= position + 4 + length {
                return String::from_utf8_lossy(&request).to_string();
            }
        }
    }
}

fn authorization_header(request: &str) -> String {
    request
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
        .map(|line| {
            line.split_once(':')
                .expect("a header has a colon")
                .1
                .trim()
                .to_string()
        })
        .unwrap_or_default()
}

/// Rejects the first request with 401, answers the second with one SSE turn.
///
/// Returns the base URL and every `Authorization` header seen, in order.
async fn serve_rejection_then_success() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&seen);
    tokio::spawn(async move {
        for attempt in 0..2 {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let request = read_request(&mut socket).await;
            recorder
                .lock()
                .expect("header lock")
                .push(authorization_header(&request));
            if attempt == 0 {
                let body = r#"{"error":{"message":"invalid api key"}}"#;
                let response = format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            } else {
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n\
                            data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
            let _ = socket.flush().await;
        }
    });
    (format!("http://127.0.0.1:{port}"), seen)
}

fn model(base_url: &str) -> Model {
    Model {
        id: "test-model".to_string(),
        base_url: base_url.to_string(),
        api_key: "sk-stale".to_string(),
        max_tokens: None,
        temperature: None,
        thinking: None,
    }
}

async fn collect(provider: &OpenAiProvider, base_url: &str) -> (String, Option<String>) {
    let messages = vec![Message::User {
        content: "hi".to_string(),
        images: Vec::new(),
        timestamp: 0,
    }];
    let tools: Vec<ToolSpec> = Vec::new();
    let request = ChatRequest {
        system_prompt: "sys",
        messages: &messages,
        tools: &tools,
    };
    let mut events = provider.stream(&model(base_url), request).await.unwrap();
    let mut text = String::new();
    let mut error = None;
    while let Some(event) = events.recv().await {
        match event {
            AssistantEvent::TextDelta { delta } => text.push_str(&delta),
            AssistantEvent::Error { message } => {
                error = Some(message);
                break;
            }
            AssistantEvent::Done { .. } => break,
            _ => {}
        }
    }
    (text, error)
}

#[tokio::test]
async fn a_rejected_key_is_refetched_once_and_the_request_is_retried() {
    let (base_url, seen) = serve_rejection_then_success().await;
    let refresher = Arc::new(RefreshingKey::new(
        "echo sk-refreshed",
        std::env::temp_dir(),
        "sk-stale",
    ));
    let provider = OpenAiProvider::new().unwrap().with_refresh(Some(refresher));

    let (text, error) = collect(&provider, &base_url).await;
    assert!(error.is_none(), "the retry should succeed: {error:?}");
    assert_eq!(text, "ok");

    let headers = seen.lock().expect("header lock").clone();
    assert_eq!(headers.len(), 2, "exactly one retry: {headers:?}");
    assert_eq!(headers[0], "Bearer sk-stale");
    assert_eq!(
        headers[1], "Bearer sk-refreshed",
        "the retry must carry the refetched key"
    );
}

#[tokio::test]
async fn without_a_command_a_rejected_key_fails_on_the_first_attempt() {
    let (base_url, seen) = serve_rejection_then_success().await;
    let provider = OpenAiProvider::new().unwrap();

    let (_text, error) = collect(&provider, &base_url).await;
    let error = error.expect("a rejected key is reported");
    assert!(error.contains("401"), "{error}");
    // No refetcher, no retry: one request, one failure.
    let headers = seen.lock().expect("header lock").clone();
    assert_eq!(headers.len(), 1, "{headers:?}");
    // Give the server task a moment to notice the dropped connection.
    tokio::time::sleep(Duration::from_millis(20)).await;
}
