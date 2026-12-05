//! Binary-safe transfer.download test.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{Scope, load_components, RiskLevel};

fn work_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-transfer-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spawn_binary() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer);
            let body: [u8; 8] = [0, 1, 2, 3, 250, 251, 252, 255];
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    port
}

#[tokio::test]
async fn transfer_download_preserves_binary_bytes() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/components/wt.transfer.wasm");
    if !source.is_file() {
        return;
    }
    let components = work_dir().join("components");
    std::fs::create_dir_all(&components).unwrap();
    std::fs::copy(&source, components.join("wt.transfer.wasm")).unwrap();
    let data = work_dir().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let registry = ToolRegistry::new(load_components(
        &components,
        data.clone(),
        &Scope::default(),
        RiskLevel::Low,
    ));
    let port = spawn_binary();
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "transfer_download",
            &json!({
                "url": format!("http://127.0.0.1:{port}/blob.bin"),
                "save_name": "blob.bin",
                "store": true,
                "raw_threshold": 1
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    let details = output.details.as_ref().expect("download details").to_string();
    assert!(details.contains("\"stored\":true"), "{details}");
    assert!(details.contains("\"bytes\":8"), "{details}");
    let stored = data.join("wt.transfer/raw/downloads/blob.bin");
    let bytes = std::fs::read(&stored).expect("stored binary");
    assert_eq!(bytes, [0, 1, 2, 3, 250, 251, 252, 255]);
}

#[tokio::test]
async fn transfer_upload_raw_sends_body() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/components/wt.transfer.wasm");
    if !source.is_file() {
        return;
    }
    let components = work_dir().join("components-raw");
    std::fs::create_dir_all(&components).unwrap();
    std::fs::copy(&source, components.join("wt.transfer.wasm")).unwrap();
    let data = work_dir().join("data-raw");
    std::fs::create_dir_all(&data).unwrap();
    let registry = ToolRegistry::new(load_components(
        &components,
        data,
        &Scope::default(),
        RiskLevel::Medium,
    ));
    let (tx, rx) = std::sync::mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 4096];
        let read = stream.read(&mut buffer).unwrap_or(0);
        let request = String::from_utf8_lossy(&buffer[..read]).to_string();
        let body = request.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        let _ = tx.send(body);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
    });
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "transfer_upload",
            &json!({
                "url": format!("http://127.0.0.1:{port}/upload"),
                "file": "remote.txt",
                "content": "hello-raw-body",
                "mode": "raw",
                "content_type": "text/plain"
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert_eq!(rx.recv().unwrap(), "hello-raw-body");
}
