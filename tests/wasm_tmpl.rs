//! End-to-end nuclei template scan with a local template directory.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{RiskLevel, Scope, load_components};

fn work_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-tmpl-{}", std::process::id()));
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
            let _ = stream.read(&mut buffer);
            let body = r#"{"token":"abc"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    port
}

fn prepare(components: &Path, templates: &Path) -> ToolRegistry {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/plugins/wt.tmpl/component.wasm");
    if !source.is_file() {
        panic!("missing {}", source.display());
    }
    std::fs::create_dir_all(components).unwrap();
    std::fs::copy(&source, components.join("wt.tmpl.wasm")).unwrap();
    let scope = Scope {
        allow_any: true,
        read_roots: vec![templates.to_path_buf()],
        ..Scope::default()
    };
    ToolRegistry::new(load_components(components, work_dir(), &scope))
        .with_risk_limit(RiskLevel::High)
}

#[tokio::test]
async fn tmpl_scan_loads_yaml_from_dir_and_runs_size_json() {
    let components = work_dir().join("components");
    let templates = work_dir().join("templates");
    std::fs::create_dir_all(&templates).unwrap();
    std::fs::write(
        templates.join("mock.yaml"),
        r#"id: mock-200
info:
  name: Mock 200
  author: test
  severity: info
  tags: mock
http:
  - method: GET
    path:
      - "{{BaseURL}}/"
    extractors:
      - type: json
        name: token
        json:
          - ".token"
    matchers:
      - type: size
        size:
          - 15
      - type: word
        words:
          - "abc"
"#,
    )
    .unwrap();
    let port = spawn_server();
    let registry = prepare(&components, &templates);
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "tmpl_scan",
            &json!({
                "target": format!("http://127.0.0.1:{port}/"),
                "dir": templates.to_string_lossy(),
                "tags": "mock",
                "max_templates": 5
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("命中 1 条"), "{}", output.text);
    let details = output.details.as_ref().expect("scan details").to_string();
    assert!(details.contains("abc"), "{details}");
}
