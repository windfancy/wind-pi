//! Provider tests against a local HTTP server: chunk boundaries, HTTP errors,
//! and streams that stop without a completion marker.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wind_pi::ai::ChatRequest;
use wind_pi::ai::Provider;
use wind_pi::ai::event::AssistantEvent;
use wind_pi::ai::openai::OpenAiProvider;
use wind_pi::ai::types::{Message, Model, ToolSpec};

async fn read_request(socket: &mut TcpStream) {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = socket.read(&mut buffer).await.unwrap();
        if read == 0 {
            return;
        }
        request.extend_from_slice(&buffer[..read]);
        if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..position]);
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
                return;
            }
        }
    }
}

async fn serve_chunked(chunks: Vec<Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        for chunk in chunks {
            socket
                .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                .await
                .unwrap();
            socket.write_all(&chunk).await.unwrap();
            socket.write_all(b"\r\n").await.unwrap();
            socket.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        socket.write_all(b"0\r\n\r\n").await.unwrap();
    });
    format!("http://127.0.0.1:{port}")
}

async fn serve_status(status: &str, body: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let status = status.to_string();
    let body = body.to_string();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    format!("http://127.0.0.1:{port}")
}

async fn stream(base_url: &str) -> tokio::sync::mpsc::UnboundedReceiver<AssistantEvent> {
    let provider = OpenAiProvider::new().unwrap();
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
    provider.stream(&model, request).await.unwrap()
}

#[tokio::test]
async fn decodes_utf8_split_across_network_chunks() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"你好世界\"},\"finish_reason\":null}]}\n\n\
               data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
               data: [DONE]\n\n";
    // Split inside the three-byte character `好`.
    let split = sse.find('好').unwrap() + 1;
    let base_url = serve_chunked(vec![
        sse.as_bytes()[..split].to_vec(),
        sse.as_bytes()[split..].to_vec(),
    ])
    .await;

    let mut events = stream(&base_url).await;
    let mut text = String::new();
    let mut done = false;
    while let Some(event) = events.recv().await {
        match event {
            AssistantEvent::TextDelta { delta } => text.push_str(&delta),
            AssistantEvent::Done { .. } => {
                done = true;
                break;
            }
            AssistantEvent::Error { message } => panic!("unexpected error: {message}"),
            _ => {}
        }
    }
    assert_eq!(text, "你好世界");
    assert!(done);
}

#[tokio::test]
async fn reports_http_errors_with_the_provider_message() {
    let base_url = serve_status(
        "400 Bad Request",
        r#"{"error":{"message":"The supported API model names are a, b"}}"#,
    )
    .await;

    let mut events = stream(&base_url).await;
    let mut error = None;
    while let Some(event) = events.recv().await {
        if let AssistantEvent::Error { message } = event {
            error = Some(message);
            break;
        }
    }
    let error = error.expect("expected an error event");
    assert!(error.contains("400"));
    assert!(error.contains("supported API model names"));
}

#[tokio::test]
async fn finishes_a_stream_without_the_done_marker() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n\
               data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    let base_url = serve_chunked(vec![sse.as_bytes().to_vec()]).await;

    let mut events = stream(&base_url).await;
    let mut saw_done = false;
    while let Some(event) = events.recv().await {
        if matches!(event, AssistantEvent::Done { .. }) {
            saw_done = true;
            break;
        }
    }
    assert!(saw_done);
}

#[tokio::test]
async fn errors_when_the_stream_stops_without_a_marker() {
    let sse =
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
    let base_url = serve_chunked(vec![sse.as_bytes().to_vec()]).await;

    let mut events = stream(&base_url).await;
    let mut error = None;
    while let Some(event) = events.recv().await {
        if let AssistantEvent::Error { message } = event {
            error = Some(message);
            break;
        }
    }
    assert!(
        error
            .expect("expected an error event")
            .contains("ended before completion")
    );
}

#[tokio::test]
async fn anthropic_streams_text_and_usage() {
    use wind_pi::ai::anthropic::AnthropicProvider;

    let sse = "event: message_start\n\
               data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\n\
               event: content_block_start\n\
               data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
               event: content_block_delta\n\
               data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n\
               event: message_delta\n\
               data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n\
               event: message_stop\n\
               data: {\"type\":\"message_stop\"}\n\n";
    let base_url = serve_chunked(vec![sse.as_bytes().to_vec()]).await;

    let provider = AnthropicProvider::new().unwrap();
    let model = Model {
        id: "claude-sonnet-4-5".to_string(),
        base_url: base_url.clone(),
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
    let mut events = provider.stream(&model, request).await.unwrap();

    let mut text = String::new();
    let mut usage = None;
    while let Some(event) = events.recv().await {
        match event {
            AssistantEvent::TextDelta { delta } => text.push_str(&delta),
            AssistantEvent::Done { usage: report, .. } => {
                usage = Some(report);
                break;
            }
            AssistantEvent::Error { message } => panic!("unexpected error: {message}"),
            _ => {}
        }
    }
    assert_eq!(text, "Hi");
    assert_eq!(usage.unwrap().input, 5);
}

#[tokio::test]
async fn anthropic_reports_http_errors() {
    use wind_pi::ai::anthropic::AnthropicProvider;

    let base_url = serve_status(
        "401 Unauthorized",
        r#"{"error":{"type":"authentication_error","message":"invalid api key"}}"#,
    )
    .await;

    let provider = AnthropicProvider::new().unwrap();
    let model = Model {
        id: "claude-sonnet-4-5".to_string(),
        base_url: base_url.clone(),
        api_key: "bad".to_string(),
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
    let mut events = provider.stream(&model, request).await.unwrap();

    let mut error = None;
    while let Some(event) = events.recv().await {
        if let AssistantEvent::Error { message } = event {
            error = Some(message);
            break;
        }
    }
    let error = error.expect("expected an error event");
    assert!(error.contains("401"));
    assert!(error.contains("invalid api key"));
}
