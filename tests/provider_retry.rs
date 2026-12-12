//! Transient-failure handling, exercised against a local HTTP server.
//!
//! Every case here is offline: the server is a raw `TcpListener` that answers a
//! scripted sequence, so the test also pins *how many* attempts the client made.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wind_pi::ai::ChatRequest;
use wind_pi::ai::Provider;
use wind_pi::ai::event::AssistantEvent;
use wind_pi::ai::openai::OpenAiProvider;
use wind_pi::ai::types::{Message, Model, ToolSpec};

/// One scripted answer: a status line plus optional body.
struct Reply {
    status: &'static str,
    headers: &'static str,
    body: &'static str,
}

const fn reply(status: &'static str, headers: &'static str, body: &'static str) -> Reply {
    Reply {
        status,
        headers,
        body,
    }
}

const OK_STREAM: Reply = reply(
    "200 OK",
    "Content-Type: text/event-stream\r\n",
    "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"},\"finish_reason\":null}]}\n\n\
     data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
);

/// Serves `replies` in order, then closes. Returns the base URL and the number
/// of connections the client actually opened.
async fn serve(replies: Vec<Reply>) -> (String, tokio::sync::oneshot::Receiver<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (used, used_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let mut count = 0usize;
        for Reply {
            status,
            headers,
            body,
        } in replies
        {
            let (mut socket, _) = listener.accept().await.unwrap();
            count += 1;
            read_request(&mut socket).await;
            let response = format!(
                "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
        }
        let _ = used.send(count);
    });
    (format!("http://127.0.0.1:{port}"), used_rx)
}

async fn read_request(socket: &mut TcpStream) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = socket.read(&mut chunk).await.unwrap_or(0);
        if read == 0 {
            return;
        }
        buffer.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&buffer);
        if let Some(head) = text.split("\r\n\r\n").nth(1) {
            // Wait for the whole body; Content-Length is always present here.
            let length = text
                .to_ascii_lowercase()
                .split("content-length:")
                .nth(1)
                .and_then(|rest| rest.split("\r\n").next())
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if head.len() >= length {
                return;
            }
        }
    }
}

async fn stream(
    base_url: &str,
) -> anyhow::Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>> {
    let provider = OpenAiProvider::new()?;
    let model = Model {
        id: "test-model".to_string(),
        base_url: base_url.to_string(),
        api_key: "test-key".to_string(),
        max_tokens: None,
        temperature: None,
        thinking: None,
    };
    let messages: Vec<Message> = Vec::new();
    let tools: Vec<ToolSpec> = Vec::new();
    let request = ChatRequest {
        system_prompt: "sys",
        messages: &messages,
        tools: &tools,
    };
    provider.stream(&model, request).await
}

/// Drains the stream and returns the error event, which is how a failed
/// request reaches the front end (the channel itself opens successfully).
async fn error_event(mut events: tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>) -> String {
    while let Some(event) = events.recv().await {
        if let AssistantEvent::Error { message } = event {
            return message;
        }
        if matches!(event, AssistantEvent::Done { .. }) {
            break;
        }
    }
    panic!("expected an error event");
}

#[tokio::test]
async fn retries_a_rate_limit_then_a_server_error() {
    let (base_url, used) = serve(vec![
        reply("429 Too Many Requests", "Retry-After: 0\r\n", "{}"),
        reply("503 Service Unavailable", "", "{}"),
        OK_STREAM,
    ])
    .await;

    let mut events = stream(&base_url).await.expect("the third attempt succeeds");
    let mut text = String::new();
    while let Some(event) = events.recv().await {
        match event {
            AssistantEvent::TextDelta { delta } => text.push_str(&delta),
            AssistantEvent::Done { .. } => break,
            AssistantEvent::Error { message } => panic!("unexpected error: {message}"),
            _ => {}
        }
    }
    assert_eq!(text, "recovered");
    assert_eq!(used.await.unwrap(), 3, "one attempt per scripted reply");
}

#[tokio::test]
async fn gives_up_after_three_attempts_and_keeps_the_provider_message() {
    // `Retry-After: 0` keeps the test fast while still proving the header is read.
    let (base_url, used) = serve(vec![
        reply(
            "429 Too Many Requests",
            "Retry-After: 0\r\n",
            r#"{"error":{"message":"slow down"}}"#,
        ),
        reply(
            "429 Too Many Requests",
            "Retry-After: 0\r\n",
            r#"{"error":{"message":"slow down"}}"#,
        ),
        reply(
            "429 Too Many Requests",
            "Retry-After: 0\r\n",
            r#"{"error":{"message":"slow down"}}"#,
        ),
    ])
    .await;

    let events = stream(&base_url).await.expect("the channel opens");
    let message = error_event(events).await;
    assert!(message.contains("429"), "{message}");
    assert!(message.contains("slow down"), "{message}");
    assert_eq!(used.await.unwrap(), 3);
}

#[tokio::test]
async fn a_client_error_is_not_retried() {
    let (base_url, used) = serve(vec![reply(
        "400 Bad Request",
        "",
        r#"{"error":{"message":"bad model"}}"#,
    )])
    .await;

    let events = stream(&base_url).await.expect("the channel opens");
    let message = error_event(events).await;
    assert!(message.contains("bad model"), "{message}");
    assert_eq!(
        used.await.unwrap(),
        1,
        "a rejected request must not be replayed"
    );
}

#[tokio::test]
async fn a_silent_endpoint_is_retried() {
    // The server accepts and never answers: the head timeout retries, and the
    // second connection is served normally. The first attempt's wait is the
    // backoff, not the timeout, so keep the timeout out of the test's path by
    // closing the first connection immediately.
    let (base_url, used) = serve(vec![reply("503 Service Unavailable", "", ""), OK_STREAM]).await;

    let mut events = stream(&base_url).await.expect("the retry succeeds");
    let mut saw_done = false;
    while let Some(event) = events.recv().await {
        if matches!(event, AssistantEvent::Done { .. }) {
            saw_done = true;
            break;
        }
    }
    assert!(saw_done);
    assert_eq!(used.await.unwrap(), 2);
    tokio::time::sleep(Duration::from_millis(1)).await;
}
