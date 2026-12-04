//! Integration test for the compute-only wasm path.

use std::path::Path;

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{RiskLevel, Scope, load_components};

fn component_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata")
}

fn data_dir() -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-data-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn loads_compute_component_and_calls_hash_identify() {
    let tools = load_components(&component_dir(), data_dir(), &Scope::default(), RiskLevel::Low);
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    assert!(names.contains(&"hash_identify"), "tools: {names:?}");
    assert!(names.contains(&"enc_transform"), "tools: {names:?}");
    assert!(names.contains(&"wordlist_mutate"), "tools: {names:?}");

    let registry = ToolRegistry::new(tools);
    let output = registry
        .execute(
            "hash_identify",
            &json!({ "hash": "5d41402abc4b2a76b9719d911017c592" }),
            &ToolContext::new("."),
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("识别"), "{}", output.text);

    let output = registry
        .execute(
            "wordlist_mutate",
            &json!({ "words": ["admin"] }),
            &ToolContext::new("."),
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(!output.text.is_empty());
}

#[tokio::test]
async fn tool_specs_use_provider_safe_names() {
    let tools = load_components(&component_dir(), data_dir(), &Scope::default(), RiskLevel::Low);
    let registry = ToolRegistry::new(tools);
    let specs = registry.specs();
    assert!(specs.iter().any(|spec| spec.name == "hash_identify"));
    assert!(specs.iter().all(|spec| !spec.name.contains('.')));
}

#[tokio::test]
async fn concurrent_compute_calls_use_the_pool() {
    let registry = std::sync::Arc::new(ToolRegistry::new(load_components(
        &component_dir(),
        data_dir(),
        &Scope::default(),
        RiskLevel::Low,
    )));
    let left = registry.clone();
    let right = registry.clone();
    let (a, b) = tokio::join!(
        async move {
            left.execute(
                "hash_identify",
                &json!({ "hash": "5d41402abc4b2a76b9719d911017c592" }),
                &ToolContext::new("."),
            )
            .await
        },
        async move {
            right.execute(
                "enc_transform",
                &json!({ "text": "hello", "ops": "b64e" }),
                &ToolContext::new("."),
            )
            .await
        }
    );
    assert!(!a.is_error, "{}", a.text);
    assert!(!b.is_error, "{}", b.text);
}
