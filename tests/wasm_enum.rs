//! End-to-end enum component test against a local mock HTTP server.

use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::Path;

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{Scope, load_components};

fn data_dir() -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-enum-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let first = request.lines().next().unwrap_or("");
            let path = first.split_whitespace().nth(1).unwrap_or("/");
            let host = request
                .lines()
                .find(|line| line.to_ascii_lowercase().starts_with("host:"))
                .unwrap_or("");
            let (status, body) = if path.starts_with("/search") {
                if path.contains("q=secret") {
                    (200, "found")
                } else {
                    (404, "nope")
                }
            } else if path == "/admin" {
                (200, "admin panel")
            } else if path == "/" && host.contains("admin.example.com") {
                (200, "vhost admin")
            } else if path == "/" {
                (200, "default site")
            } else {
                (404, "nope")
            };
            let reason = if status == 200 { "OK" } else { "Not Found" };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    port
}

fn registry(components: &Path) -> ToolRegistry {
    ToolRegistry::new(load_components(
        components,
        data_dir(),
        &Scope {
            allow_any: true,
            ..Scope::default()
        },
    ))
}

fn copy_component() -> Option<std::path::PathBuf> {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/plugins/wt.enum/component.wasm");
    if !source.is_file() {
        return None;
    }
    let dir = data_dir().join("components");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(&source, dir.join("wt.enum.wasm")).unwrap();
    Some(dir)
}

#[tokio::test]
async fn enum_tools_find_mock_hits() {
    let Some(components) = copy_component() else {
        return;
    };
    let port = spawn_server();
    let registry = registry(&components);
    let context = ToolContext::new(".");

    let output = registry
        .execute(
            "enum_dir",
            &json!({
                "target": format!("http://127.0.0.1:{port}/"),
                "wordlist": ["admin", "missing"],
                "max_requests": 4,
                "use_job": true,
                "wait_ms": 5000
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("命中 1"), "{}", output.text);
    let details = output.details.as_ref().expect("dir details").to_string();
    assert!(details.contains("/admin"), "{details}");

    let output = registry
        .execute(
            "enum_vhost",
            &json!({
                "target": format!("http://127.0.0.1:{port}/"),
                "domain": "example.com",
                "wordlist": ["admin", "missing"],
                "max_requests": 4
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(
        output.text.contains("1 个命中"),
        "{} details={}",
        output.text,
        serde_json::to_string(&output.details).unwrap_or_default()
    );

    let output = registry
        .execute(
            "enum_fuzz",
            &json!({
                "target": format!("http://127.0.0.1:{port}/search?q=FUZZ"),
                "wordlist": ["secret", "nope"],
                "max_requests": 4
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("1 个命中"), "{}", output.text);

    let dns_port = spawn_dns();
    let output = registry
        .execute(
            "enum_dns",
            &json!({
                "domain": "example.test",
                "wordlist": ["www", "missing"],
                "resolver": format!("127.0.0.1:{dns_port}"),
                "max_requests": 4
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("1 个命中"), "{}", output.text);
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
            let hit = name == "www.example.test";
            let mut response = vec![query[0], query[1], 0x81, 0x80];
            response.extend_from_slice(&1u16.to_be_bytes());
            response.extend_from_slice(&(if hit { 1u16 } else { 0u16 }).to_be_bytes());
            response.extend_from_slice(&0u16.to_be_bytes());
            response.extend_from_slice(&0u16.to_be_bytes());
            response.extend_from_slice(&query[12..]);
            if hit {
                response
                    .extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 1, 2, 3, 4]);
            }
            let _ = socket.send_to(&response, peer);
        }
    });
    port
}
