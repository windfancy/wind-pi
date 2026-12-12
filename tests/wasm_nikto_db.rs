//! End-to-end scan.nikto-db with a local db_tests entry.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{RiskLevel, Scope, load_components};

fn work_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-nikto-db-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 1024];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let path = request.split_whitespace().nth(1).unwrap_or("/");
            let (status, body) = if path == "/admin" {
                (200, "admin panel")
            } else if path == "/.git/HEAD" {
                (200, "ref: refs/heads/main")
            } else {
                (404, "nope")
            };
            let response = format!(
                "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                if status == 200 { "OK" } else { "Not Found" },
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    port
}

#[tokio::test]
async fn nikto_db_matches_code_and_body() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/plugins/wt.scan-web/component.wasm");
    if !source.is_file() {
        return;
    }
    let components = work_dir().join("components");
    std::fs::create_dir_all(&components).unwrap();
    std::fs::copy(&source, components.join("wt.scan-web.wasm")).unwrap();
    let db = work_dir().join("db_tests");
    std::fs::write(
        &db,
        "\"000001\",\"\",\"b\",\"/admin\",\"GET\",\"CODE:200&&BODY:admin\",\"mock admin entry\",\"\",\"\"\n",
    )
    .unwrap();
    let scope = Scope {
        allow_any: true,
        read_roots: vec![db.clone()],
        ..Scope::default()
    };
    let registry = ToolRegistry::new(load_components(&components, work_dir(), &scope))
        .with_risk_limit(RiskLevel::High);
    let port = spawn_server();
    let context = ToolContext::new(".");
    let target = format!("http://127.0.0.1:{port}/");
    let first = registry
        .execute(
            "scan_nikto_db",
            &json!({
                "target": target,
                "db_path": db.to_string_lossy(),
                "tuning": "b",
                "max_paths": 5,
                "use_job": true,
                "wait_ms": 0
            }),
            &context,
        )
        .await;
    assert!(!first.is_error, "{}", first.text);
    let first_details = first.details.as_ref().expect("job details");
    let job_id = find_job_id(first_details).expect("job id");
    assert!(
        first_details.to_string().contains("mock admin entry")
            || first_details.to_string().contains("running")
    );

    let resumed = registry
        .execute(
            "scan_nikto_db",
            &json!({
                "target": target,
                "db_path": db.to_string_lossy(),
                "tuning": "b",
                "max_paths": 5,
                "use_job": true,
                "job_id": job_id,
                "wait_ms": 5000
            }),
            &context,
        )
        .await;
    assert!(!resumed.is_error, "{}", resumed.text);
    assert!(resumed.text.contains("命中 1"), "{}", resumed.text);
    let details = resumed.details.as_ref().expect("nikto details").to_string();
    assert!(details.contains("mock admin entry"), "{details}");

    let files = registry
        .execute(
            "scan_web_files",
            &json!({
                "target": format!("http://127.0.0.1:{port}/"),
                "max_paths": 3,
                "use_job": true,
                "wait_ms": 5000
            }),
            &context,
        )
        .await;
    assert!(!files.is_error, "{}", files.text);
    assert!(files.text.contains("命中 1"), "{}", files.text);
    let files_details = files.details.as_ref().expect("files details").to_string();
    assert!(files_details.contains(".git/HEAD"), "{files_details}");
}

fn find_job_id(value: &serde_json::Value) -> Option<String> {
    if let Some(id) = value.get("job_id").and_then(serde_json::Value::as_str) {
        return Some(id.to_string());
    }
    match value {
        serde_json::Value::Object(map) => map.values().find_map(find_job_id),
        serde_json::Value::Array(items) => items.iter().find_map(find_job_id),
        _ => None,
    }
}
