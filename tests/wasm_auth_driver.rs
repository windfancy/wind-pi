//! 端到端验证：auth-driver（brain）→ 宿主 job → runner（heads）的新契约链路。
//!
//! 这里用 wt.batch-lab 的回显工具作 runner，避免依赖真实网络：
//! 验证的是「字典展开 → 切段 → job 调度 → findings/hits 汇总」这条链路，
//! 协议判定本身由 wt.auth 的单元测试覆盖。

use std::path::{Path, PathBuf};

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{RiskLevel, Scope, load_components};

fn component_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata")
}

fn data_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("auth-driver-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn auth_driver_registers_and_loads_all_new_tools() {
    let tools = load_components(&component_dir(), data_dir(), &Scope::default());
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    for expected in [
        "auth_run",
        "auth_result",
        "auth_ftp",
        "auth_pop3",
        "auth_imap",
        "auth_smtp",
        "auth_telnet",
        "auth_mysql",
        "auth_postgres",
        "auth_http_form",
        "auth_http_basic",
        "auth_ssh",
    ] {
        assert!(
            names.contains(&expected),
            "missing {expected}; tools: {names:?}"
        );
    }
}

#[tokio::test]
async fn auth_driver_expands_pairs_into_segments_and_collects_findings() {
    let tools = load_components(&component_dir(), data_dir(), &Scope::default());
    let registry = ToolRegistry::new(tools).with_risk_limit(RiskLevel::High);
    let output = registry
        .execute(
            "auth_run",
            &json!({
                "runner": "wt.batch-lab::batch.echo-one",
                "pairs": ["u1:p1", "u2:p2", "u3:p3", "u4:p4"],
                "segment_size": 2,
                "concurrency": 2,
                "stop_after": 0,
                "wait_ms": 10_000
            }),
            &ToolContext::new("."),
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("job"), "{}", output.text);
}
