//! What a component may not do: the scope gate, exercised through a real
//! component instead of the host function directly.
//!
//! `src/wasm/{http,net,dns}.rs` test the denial path at the host-function
//! boundary. This file covers the other half — that a component cannot reach a
//! target the host rejected, and that the refusal is visible in the tool result
//! rather than looking like an unreachable server. Both cases run offline: the
//! denied target is never contacted, and the allowed one is a closed loopback
//! port.

use std::path::Path;

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{RiskLevel, Scope, load_components};

fn data_dir() -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-scope-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Copies the enum component once per test process, which is the cheapest one
/// that uses both `http` and `dns`.
///
/// Copied once rather than per test: the three cases below run in parallel, and
/// a second `fs::copy` onto a file another thread has open fails on Windows.
fn component_dir() -> Option<std::path::PathBuf> {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../windtoolkit-wit/dist/components/wt.enum.wasm");
        if !source.is_file() {
            return None;
        }
        let dir = data_dir().join("components");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(&source, dir.join("wt.enum.wasm")).unwrap();
        Some(dir)
    })
    .clone()
}

fn registry(components: &Path, scope: Scope) -> ToolRegistry {
    ToolRegistry::new(load_components(
        components,
        data_dir(),
        &scope,
        RiskLevel::Medium,
    ))
}

fn evidence(output: &wind_pi::tools::ToolOutput) -> String {
    let details = output
        .details
        .as_ref()
        .map(|details| details.to_string())
        .unwrap_or_default();
    format!("{}\n{details}", output.text)
}

#[tokio::test]
async fn a_target_outside_the_scope_never_gets_a_request() {
    let Some(components) = component_dir() else {
        return;
    };
    // `Scope::default()` allows loopback only, so this address is refused
    // before any socket is opened.
    let registry = registry(&components, Scope::default());
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "enum_dir",
            &json!({
                "target": "http://203.0.113.7/",
                "wordlist": ["admin"],
                "max_requests": 2
            }),
            &context,
        )
        .await;
    let evidence = evidence(&output);
    assert!(
        evidence.contains("is not in the authorized scope"),
        "the host's scope denial must reach the caller, got: {evidence}"
    );
    // Nothing was scanned: a denial is not a "0 hits" result that looks like a
    // finished scan.
    assert!(
        !evidence.contains("命中"),
        "a refused target is not a finished scan: {evidence}"
    );
}

#[tokio::test]
async fn dns_enumeration_follows_the_same_scope() {
    let Some(components) = component_dir() else {
        return;
    };
    let registry = registry(&components, Scope::default());
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "enum_dns",
            &json!({
                "domain": "example.test",
                "wordlist": ["www"],
                "max_requests": 2
            }),
            &context,
        )
        .await;
    let evidence = evidence(&output);
    assert!(
        evidence.contains("is not in the authorized scope"),
        "a domain outside the scope must be refused, got: {evidence}"
    );
}

#[tokio::test]
async fn an_allowed_host_gets_past_the_scope_and_fails_on_the_socket_instead() {
    let Some(components) = component_dir() else {
        return;
    };
    // Port 1 on loopback: allowed by scope, and refusing connections. The
    // failure must be a connection error, not a scope denial — otherwise the
    // test above would pass for the wrong reason.
    let registry = registry(&components, Scope::default());
    let context = ToolContext::new(".");
    let output = registry
        .execute(
            "enum_dir",
            &json!({
                "target": "http://127.0.0.1:1/",
                "wordlist": ["admin"],
                "max_requests": 1
            }),
            &context,
        )
        .await;
    let evidence = evidence(&output);
    assert!(
        !evidence.contains("not in the authorized scope"),
        "loopback is inside the default scope: {evidence}"
    );
}
