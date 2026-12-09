//! End-to-end auth component test against a local mock FTP server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{RiskLevel, Scope, load_components};

fn data_dir() -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-auth-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spawn_ftp() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.write_all(b"220 mock ftp\r\n");
            let mut buffer = [0u8; 1024];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let command = String::from_utf8_lossy(&buffer[..read]).to_string();
            if command.to_ascii_uppercase().starts_with("USER ") {
                let _ = stream.write_all(b"331 password required\r\n");
                let read = stream.read(&mut buffer).unwrap_or(0);
                let pass = String::from_utf8_lossy(&buffer[..read]).to_string();
                if pass.contains("secret") {
                    let _ = stream.write_all(b"230 login ok\r\n");
                } else {
                    let _ = stream.write_all(b"530 login incorrect\r\n");
                }
            }
        }
    });
    port
}

#[tokio::test]
async fn auth_ftp_completes_a_real_login() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/plugins/wt.auth/component.wasm");
    if !source.is_file() {
        return;
    }
    let components = data_dir().join("components");
    std::fs::create_dir_all(&components).unwrap();
    std::fs::copy(&source, components.join("wt.auth.wasm")).unwrap();
    let port = spawn_ftp();
    let registry = ToolRegistry::new(load_components(
        &components,
        data_dir(),
        &Scope::default(),
    ))
    .with_risk_limit(RiskLevel::High);
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "auth_ftp",
            &json!({
                "host": "127.0.0.1",
                "port": port,
                "credentials": [{ "user": "admin", "pass": "secret" }]
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("1 命中"), "{}", output.text);
    let details = output.details.as_ref().expect("auth details").to_string();
    assert!(details.contains("\"ok\":true"), "{details}");

    let http_port = spawn_http();
    let output = registry
        .execute(
            "auth_http_form",
            &json!({
                "url": format!("http://127.0.0.1:{http_port}/login"),
                "form": "user=^USER^&pass=^PASS^",
                "success": "welcome",
                "credentials": [{ "user": "admin", "pass": "secret" }]
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(
        output.text.contains("1 命中"),
        "{} details={}",
        output.text,
        serde_json::to_string(&output.details).unwrap_or_default()
    );
    let mysql_port = spawn_mysql();
    let output = registry
        .execute(
            "auth_mysql",
            &json!({
                "host": "127.0.0.1",
                "port": mysql_port,
                "credentials": [{ "user": "admin", "pass": "secret" }]
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("1 命中"), "{}", output.text);
}

fn spawn_http() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
            if body.contains("user=admin&pass=secret") {
                let response = "HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nwelcome";
                let _ = stream.write_all(response.as_bytes());
            } else {
                let response = "HTTP/1.1 403 Forbidden\r\nContent-Length: 3\r\n\r\nbad";
                let _ = stream.write_all(response.as_bytes());
            }
        }
    });
    port

}

fn spawn_mysql() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut payload = vec![10u8];
            payload.extend_from_slice(b"8.0.0-mock\0");
            payload.extend_from_slice(&1u32.to_le_bytes());
            payload.extend_from_slice(b"12345678");
            payload.push(0);
            payload.extend_from_slice(&0xffffu16.to_le_bytes());
            payload.push(33);
            payload.extend_from_slice(&2u16.to_le_bytes());
            payload.extend_from_slice(&0xffffu16.to_le_bytes());
            payload.push(21);
            payload.extend_from_slice(&[0u8; 10]);
            payload.extend_from_slice(b"abcdefghijkl");
            payload.push(0);
            payload.extend_from_slice(b"mysql_native_password\0");
            let mut greeting = vec![
                (payload.len() & 0xff) as u8,
                ((payload.len() >> 8) & 0xff) as u8,
                ((payload.len() >> 16) & 0xff) as u8,
                0,
            ];
            greeting.extend_from_slice(&payload);
            let _ = stream.write_all(&greeting);
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let ok: [u8; 11] = [7, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0];
            let _ = stream.write_all(&ok);
        }
    });
    port
}

