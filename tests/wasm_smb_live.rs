use serde_json::json;
use std::path::{Path, PathBuf};
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{Scope, load_components};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata")
}
fn data() -> PathBuf {
    let d = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("smb-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
#[ignore = "需要 SMB_TEST_HOST/USER/PASS"]
async fn smb_batch_attempt_reaches_auth_decision() {
    let host = std::env::var("SMB_TEST_HOST").expect("SMB_TEST_HOST");
    let user = std::env::var("SMB_TEST_USER").expect("SMB_TEST_USER");
    let pass = std::env::var("SMB_TEST_PASS").expect("SMB_TEST_PASS");
    let domain = std::env::var("SMB_TEST_DOMAIN").unwrap_or_else(|_| "WORKGROUP".to_string());

    let mut scope = Scope::default();
    scope.allow_hosts.push(host.clone());
    let tools = load_components(&dir(), data(), &scope);
    let registry = ToolRegistry::new(tools);
    let out = registry
        .execute(
            "auth_smb",
            &json!({
                "host": host, "port": 445,
                "credentials": [{ "user": user, "pass": pass }],
                "domain": domain, "timeout_secs": 5, "segment": 0
            }),
            &ToolContext::new("."),
        )
        .await;
    println!("SMB OUTPUT: {}", out.text);
    println!("SMB DETAIL: {:?}", out.details);
    assert!(!out.is_error, "tool error: {}", out.text);
}
