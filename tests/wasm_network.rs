//! End-to-end tests for the networked tools, against a local HTTP server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;

use serde_json::json;
use wind_pi::tools::{ApprovalDecision, ApprovalHandle, Grants, ToolContext, ToolRegistry};
use wind_pi::wasm::{RiskLevel, Scope, load_components};

fn component_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata")
}

fn data_dir(name: &str) -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-net-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spawn_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 8192];
            let Ok(read) = stream.read(&mut buffer) else {
                continue;
            };
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let mut lines = request.lines();
            let request_line = lines.next().unwrap_or_default();
            let path = request_line.split_whitespace().nth(1).unwrap_or("/");
            let cookie = request
                .lines()
                .find(|line| line.to_ascii_lowercase().starts_with("cookie:"))
                .unwrap_or("");
            let (status, extra, body) = match path {
                "/login" => (
                    "302 Found",
                    "Location: /welcome\r\nSet-Cookie: sid=ok; Path=/\r\n",
                    String::new(),
                ),
                "/welcome" => (
                    "200 OK",
                    "",
                    format!(
                        "<html><head><title>welcome</title></head><body>{cookie}</body></html>"
                    ),
                ),
                _ => (
                    "200 OK",
                    "X-Powered-By: wasm-smoke/1.0\r\n",
                    "<html><head><title>wasm smoke</title></head><body>\
                     <a href=\"/next\">next</a>\
                     <form action=\"/login\" method=\"post\"><input name=\"user\"></form>\
                     </body></html>"
                        .to_string(),
                ),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    port
}

fn registry(allow_risk: RiskLevel, scope: Scope) -> ToolRegistry {
    ToolRegistry::new(load_components(&component_dir(), data_dir("data"), &scope))
        .with_risk_limit(allow_risk)
}

#[tokio::test]
async fn loads_network_components_and_calls_web_get() {
    let port = spawn_server();
    let registry = registry(RiskLevel::High, Scope::default());
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "web_get",
            &json!({ "url": format!("http://127.0.0.1:{port}/") }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("wasm smoke"), "{}", output.text);

    let output = registry
        .execute(
            "scan_web_methods",
            &json!({ "target": format!("http://127.0.0.1:{port}/") }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("发现"), "{}", output.text);
}

#[test]
fn a_component_without_prompt_sections_injects_nothing() {
    let dir = component_dir();
    if !dir.is_dir() {
        eprintln!("skipping: no component directory at {}", dir.display());
        return;
    }
    // `prompt-sections` is read at load time for every component. The shipped
    // components declare none, so the registry must stay quiet; the rendering
    // and dedup rules are covered by unit tests.
    assert!(
        registry(RiskLevel::High, Scope::default())
            .prompt_section()
            .is_none()
    );
}

#[tokio::test]
async fn session_redirects_keep_cookies() {
    let port = spawn_server();
    let registry = registry(RiskLevel::High, Scope::default());
    let context = ToolContext::new(".");
    let base = format!("http://127.0.0.1:{port}/");

    let output = registry
        .execute(
            "web_open",
            &json!({ "session": "s1", "url": base }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);

    let output = registry
        .execute(
            "web_form",
            &json!({
                "session": "s1",
                "action": format!("http://127.0.0.1:{port}/login"),
                "fields": { "user": "a", "pass": "b" }
            }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("welcome"), "{}", output.text);

    let output = registry
        .execute("web_cookies", &json!({ "session": "s1" }), &context)
        .await;
    assert!(!output.is_error, "{}", output.text);
    let details = output.details.as_ref().expect("cookie details").to_string();
    assert!(details.contains("sid"), "{details}");
}

#[tokio::test]
async fn scope_blocks_unlisted_targets() {
    let registry = registry(RiskLevel::High, Scope::default());
    let context = ToolContext::new(".");
    let output = registry
        .execute("web_get", &json!({ "url": "http://10.0.0.1/" }), &context)
        .await;
    let text = format!("{} {:?}", output.text, output.details);
    assert!(
        output.is_error || text.contains("scope") || text.contains("拒绝"),
        "{text}"
    );
}

#[tokio::test]
async fn risk_gate_blocks_medium_tools_by_default() {
    let registry = registry(RiskLevel::Low, Scope::default());
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "scan_web_methods",
            &json!({ "target": "http://127.0.0.1:1/" }),
            &context,
        )
        .await;
    assert!(output.is_error);
    assert!(output.text.contains("--allow-risk"), "{}", output.text);
}

/// The sibling windtoolkit-wit build, flattened into one directory.
///
/// `dist/plugins/<id>/component.wasm` is one directory per plugin, while the
/// loader only reads `.wasm` files directly under the directory it is handed.
fn flat_dist(name: &str) -> Option<std::path::PathBuf> {
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../windtoolkit-wit/dist/plugins");
    if !plugins.is_dir() {
        return None;
    }
    let flat = data_dir(name).join("flat");
    let _ = std::fs::remove_dir_all(&flat);
    std::fs::create_dir_all(&flat).unwrap();
    for entry in std::fs::read_dir(&plugins).unwrap().flatten() {
        let wasm = entry.path().join("component.wasm");
        if !wasm.is_file() {
            continue;
        }
        let file = format!("{}.wasm", entry.file_name().to_string_lossy());
        std::fs::copy(&wasm, flat.join(file)).unwrap();
    }
    Some(flat)
}

/// Manual integration check against the sibling windtoolkit-wit build. Skips
/// when that checkout is not present (CI does not have it).
#[test]
#[ignore = "manual integration against ../windtoolkit-wit/dist"]
fn full_windtoolkit_dist_loads_every_tool() {
    let Some(dir) = flat_dist("full") else {
        return;
    };
    let tools = load_components(
        &dir,
        data_dir("full"),
        &Scope {
            allow_any: true,
            ..Scope::default()
        },
    );
    let mut names: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();
    names.sort();
    assert_eq!(tools.len(), 78, "tools: {names:?}");
}

/// Manual CVE check against the sibling windtoolkit-wit build.
#[tokio::test]
#[ignore = "manual integration against ../windtoolkit-wit/dist"]
async fn full_dist_runs_offline_cve_scan() {
    let Some(dir) = flat_dist("cve") else {
        return;
    };
    let db = Path::new(env!("CARGO_MANIFEST_DIR")).join("../windtoolkit-wit/dist/db");
    let registry = ToolRegistry::new(load_components(
        &dir,
        data_dir("cve"),
        &Scope {
            read_roots: vec![db],
            ..Scope::default()
        },
    ));
    let output = registry
        .execute(
            "cve_scan",
            &json!({ "product": "apache", "version": "2.4.49", "max_results": 3 }),
            &ToolContext::new("."),
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("CVE") || output.details.is_some());
}

#[tokio::test]
async fn approval_handle_can_allow_a_medium_tool() {
    let port = spawn_server();
    let registry = registry(RiskLevel::Low, Scope::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let handle = ApprovalHandle::new(tx);
    let prompt = tokio::spawn(async move {
        let request = rx.recv().await.expect("approval request");
        assert_eq!(request.tool, "scan_web_methods");
        assert_eq!(request.risk, "medium");
        let _ = request.responder.send(ApprovalDecision::AllowOnce);
    });
    let context = ToolContext::new(".").with_approval(Some(handle));
    let output = registry
        .execute(
            "scan_web_methods",
            &json!({ "target": format!("http://127.0.0.1:{port}/") }),
            &context,
        )
        .await;
    prompt.await.unwrap();
    assert!(!output.is_error, "{}", output.text);
}

#[tokio::test]
async fn approval_handle_can_deny_a_medium_tool() {
    let registry = registry(RiskLevel::Low, Scope::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let handle = ApprovalHandle::new(tx);
    let prompt = tokio::spawn(async move {
        let request = rx.recv().await.expect("approval request");
        let _ = request.responder.send(ApprovalDecision::Deny);
    });
    let context = ToolContext::new(".").with_approval(Some(handle));
    let output = registry
        .execute(
            "scan_web_methods",
            &json!({ "target": "http://127.0.0.1:1/" }),
            &context,
        )
        .await;
    prompt.await.unwrap();
    assert!(output.is_error);
    // A denial is reported as a denial, with the instruction not to retry.
    assert!(output.text.contains("was not approved"), "{}", output.text);
    let details = output.details.expect("denial details");
    assert_eq!(details["needs_approval"], json!(true));
    assert_eq!(details["needed_risk"], json!("medium"));
}

#[tokio::test]
async fn a_session_grant_skips_the_prompt() {
    let port = spawn_server();
    let registry = registry(RiskLevel::Low, Scope::default());
    let grants = Grants::new();
    grants.allow_tool("scan_web_headers");
    // No approval handle at all: only the grant lets this through.
    let context = ToolContext::new(".").with_grants(grants);
    let output = registry
        .execute(
            "scan_web_headers",
            &json!({ "target": format!("http://127.0.0.1:{port}/") }),
            &context,
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
}

#[tokio::test]
async fn without_a_panel_or_a_grant_the_call_is_refused() {
    let registry = registry(RiskLevel::Low, Scope::default());
    let output = registry
        .execute(
            "scan_web_methods",
            &json!({ "target": "http://127.0.0.1:1/" }),
            &ToolContext::new("."),
        )
        .await;
    assert!(output.is_error);
    // Nobody was asked, so nothing may claim the user denied it.
    assert!(output.text.contains("no approval panel"), "{}", output.text);
    let details = output.details.expect("refusal details");
    assert_eq!(details["approval_channel"], json!(false));
}
