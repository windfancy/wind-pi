//! OOB listener end-to-end test.

use std::io::Write;
use std::net::{TcpStream, UdpSocket};
use std::path::{Path, PathBuf};

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{Scope, load_components, RiskLevel};

fn work_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-oob-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn find_key(value: &serde_json::Value, key: &str) -> Option<serde_json::Value> {
    if let Some(found) = value.get(key) {
        return Some(found.clone());
    }
    match value {
        serde_json::Value::Object(map) => map.values().find_map(|item| find_key(item, key)),
        serde_json::Value::Array(items) => items.iter().find_map(|item| find_key(item, key)),
        _ => None,
    }
}

#[tokio::test]
async fn oob_listener_captures_callback_bytes() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/components/wt.oob.wasm");
    if !source.is_file() {
        return;
    }
    let components = work_dir().join("components");
    std::fs::create_dir_all(&components).unwrap();
    std::fs::copy(&source, components.join("wt.oob.wasm")).unwrap();
    let registry = ToolRegistry::new(load_components(
        &components,
        work_dir(),
        &Scope::default(),
        RiskLevel::Low,
    ));
    let context = ToolContext::new(".");
    let listen = registry
        .execute("oob_listen", &json!({"port": 0}), &context)
        .await;
    assert!(!listen.is_error, "{}", listen.text);
    let details = listen.details.as_ref().expect("listen details");
    let id = find_key(details, "id").and_then(|value| value.as_str().map(str::to_string));
    let port = find_key(details, "port").and_then(|value| value.as_u64());
    let (Some(id), Some(port)) = (id, port) else {
        panic!("missing listener id/port: {details}");
    };
    let mut stream = TcpStream::connect(("127.0.0.1", port as u16)).unwrap();
    stream.write_all(b"hello-oob").unwrap();
    drop(stream);
    let poll = registry
        .execute(
            "oob_poll",
            &json!({"id": id, "wait_ms": 1000}),
            &context,
        )
        .await;
    assert!(!poll.is_error, "{}", poll.text);
    assert!(poll.text.contains("1 个事件"), "{}", poll.text);
    let details = poll.details.as_ref().expect("poll details").to_string();
    assert!(details.contains("hello-oob"), "{details}");
    let close = registry
        .execute("oob_close", &json!({"id": id}), &context)
        .await;
    assert!(!close.is_error, "{}", close.text);
}

#[tokio::test]
async fn oob_http_parses_callback_request() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/components/wt.oob.wasm");
    if !source.is_file() {
        return;
    }
    let components = work_dir().join("components-http");
    std::fs::create_dir_all(&components).unwrap();
    std::fs::copy(&source, components.join("wt.oob.wasm")).unwrap();
    let registry = ToolRegistry::new(load_components(
        &components,
        work_dir(),
        &Scope::default(),
        RiskLevel::Low,
    ));
    let context = ToolContext::new(".");
    let listen = registry
        .execute("oob_listen", &json!({"port": 0}), &context)
        .await;
    assert!(!listen.is_error, "{}", listen.text);
    let details = listen.details.as_ref().expect("listen details");
    let id = find_key(details, "id").and_then(|value| value.as_str().map(str::to_string));
    let port = find_key(details, "port").and_then(|value| value.as_u64());
    let (Some(id), Some(port)) = (id, port) else {
        panic!("missing listener id/port: {details}");
    };
    let mut stream = TcpStream::connect(("127.0.0.1", port as u16)).unwrap();
    stream.write_all(
        b"GET /cb?token=abc HTTP/1.1\r\nHost: callback.test\r\nX-Probe: yes\r\n\r\nbody",
    )
    .unwrap();
    drop(stream);
    let output = registry
        .execute(
            "oob_http",
            &json!({"id": id, "wait_ms": 1000, "token": "abc"}),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    let details = output.details.as_ref().expect("http details").to_string();
    assert!(details.contains("\"method\":\"GET\""), "{details}");
    assert!(details.contains("/cb"), "{details}");
    assert!(details.contains("\"token_hit\":true"), "{details}");
}


fn spawn_dns() -> u16 {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 512];
        while let Ok((read, peer)) = socket.recv_from(&mut buffer) {
            let query = &buffer[..read];
            let mut at = 12usize;
            let mut labels = Vec::new();
            while at < query.len() && query[at] != 0 {
                let len = query[at] as usize;
                at += 1;
                labels.push(String::from_utf8_lossy(&query[at..at + len]).to_string());
                at += len;
            }
            let name = labels.join(".");
            let hit = name == "tok.callback.test";
            let mut response = vec![query[0], query[1], 0x81, 0x80];
            response.extend_from_slice(&1u16.to_be_bytes());
            response.extend_from_slice(&(if hit { 1u16 } else { 0u16 }).to_be_bytes());
            response.extend_from_slice(&0u16.to_be_bytes());
            response.extend_from_slice(&0u16.to_be_bytes());
            response.extend_from_slice(&query[12..]);
            if hit {
                response.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 1, 2, 3, 4]);
            }
            let _ = socket.send_to(&response, peer);
        }
    });
    port
}

#[tokio::test]
async fn oob_dns_reports_observed_callback() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/components/wt.oob.wasm");
    if !source.is_file() {
        return;
    }
    let components = work_dir().join("components-dns");
    std::fs::create_dir_all(&components).unwrap();
    std::fs::copy(&source, components.join("wt.oob.wasm")).unwrap();
    let registry = ToolRegistry::new(load_components(
        &components,
        work_dir(),
        &Scope {
            allow_any: true,
            ..Scope::default()
        },
        RiskLevel::Low,
    ));
    let port = spawn_dns();
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "oob_dns",
            &json!({
                "domain": "callback.test",
                "token": "tok",
                "resolver": format!("127.0.0.1:{port}")
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("观察到回连"), "{}", output.text);
    let details = output.details.as_ref().expect("dns details").to_string();
    assert!(details.contains("1.2.3.4"), "{details}");
}
