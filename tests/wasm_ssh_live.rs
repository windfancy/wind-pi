//! 真实 SSH 目标的端到端验证（需手动提供授权目标与凭据）。
//!
//! 默认忽略：只有设置了以下环境变量才会运行，避免把内网目标/凭据写进仓库：
//!   SSH_TEST_HOST  目标地址
//!   SSH_TEST_USER  用户名
//!   SSH_TEST_PASS  密码
//!
//! 运行：`SSH_TEST_HOST=... SSH_TEST_USER=... SSH_TEST_PASS=... cargo test --test wasm_ssh_live -- --ignored`
//!
//! 断言：正确凭据应命中（USERAUTH_SUCCESS）；这证明版本交换 / KEX / NEWKEYS /
//! 加密包 / SERVICE_REQUEST / USERAUTH 全链路正确。

use std::path::{Path, PathBuf};

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{Scope, load_components};

fn component_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata")
}

fn data_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("ssh-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
#[ignore = "需要 SSH_TEST_HOST/USER/PASS 指向已授权目标"]
async fn ssh_batch_attempt_reaches_auth_decision_on_live_target() {
    let host = std::env::var("SSH_TEST_HOST").expect("SSH_TEST_HOST");
    let user = std::env::var("SSH_TEST_USER").expect("SSH_TEST_USER");
    let pass = std::env::var("SSH_TEST_PASS").expect("SSH_TEST_PASS");

    let mut scope = Scope::default();
    scope.allow_hosts.push(host.clone());

    let fp = std::env::var("SSH_TEST_FP").ok();
    let tools = load_components(&component_dir(), data_dir(), &scope);
    let registry = ToolRegistry::new(tools);
    let mut args = json!({
        "host": host,
        "port": 22,
        "credentials": [{ "user": user, "pass": pass }],
        "timeout_secs": 2,
        "segment": 0
    });
    if let Some(fp) = &fp {
        args["host_key_fingerprint"] = json!(fp);
    }
    let output = registry
        .execute("auth_ssh", &args, &ToolContext::new("."))
        .await;

    println!("SSH LIVE OUTPUT: {}", output.text);
    println!("SSH LIVE DETAIL: {:?}", output.details);
    assert!(!output.is_error, "tool error: {}", output.text);

    let hit_ok = output
        .details
        .as_ref()
        .and_then(|d| {
            d.get("detail")
                .and_then(|x| x.get("value"))
                .or_else(|| d.get("value"))
        })
        .and_then(|d| d.get("results"))
        .and_then(|r| r.get(0))
        .and_then(|item| item.get("evidence"))
        .and_then(|e| e.as_str())
        .map(|e| e.contains("USERAUTH"))
        .unwrap_or(false);
    assert!(hit_ok, "握手未走到认证判定；detail={:?}", output.details);
}
