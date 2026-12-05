//! http.request tool test (client-cert plumbing uses the same path).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{Scope, load_components, RiskLevel};

fn work_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-http-request-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn http_request_sends_custom_method_and_headers() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/components/wt.web.wasm");
    if !source.is_file() {
        return;
    }
    let components = work_dir().join("components");
    std::fs::create_dir_all(&components).unwrap();
    std::fs::copy(&source, components.join("wt.web.wasm")).unwrap();
    let registry = ToolRegistry::new(load_components(
        &components,
        work_dir(),
        &Scope::default(),
        RiskLevel::Medium,
    ));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 4096];
        let read = stream.read(&mut buffer).unwrap_or(0);
        tx.send(String::from_utf8_lossy(&buffer[..read]).to_string()).unwrap();
        let _ = stream.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbody");
    });
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "http_request",
            &json!({
                "url": format!("http://127.0.0.1:{port}/cb"),
                "method": "PUT",
                "headers": {"X-Test": "yes"},
                "body": "payload"
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("201"), "{}", output.text);
    let request = rx.recv().unwrap();
    assert!(request.starts_with("PUT /cb"), "{request}");
    assert!(request.to_ascii_lowercase().contains("x-test: yes"), "{request}");
    assert!(request.ends_with("payload"), "{request}");
}
