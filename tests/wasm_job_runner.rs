//! 端到端验证：组件声明 `job-runner` 后，宿主能注册它并把批处理分派进去。
//!
//! 用的是 `plugins/wt-batch-lab`（在 windtoolkit-wit 仓库），它只做回显，
//! 不含任何业务语义：这里验证的是调度链路，不是某个功能。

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
        .join(format!("job-runner-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn a_component_runner_fans_items_out_and_collects_findings() {
    let tools = load_components(&component_dir(), data_dir(), &Scope::default(), RiskLevel::Low);
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    assert!(names.contains(&"batch_run_demo"), "tools: {names:?}");
    assert!(names.contains(&"batch_echo_one"), "tools: {names:?}");

    let registry = ToolRegistry::new(tools);
    let output = registry
        .execute(
            "batch_run_demo",
            &json!({ "count": 5 }),
            &ToolContext::new("."),
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    assert!(output.text.contains("done"), "{}", output.text);
    assert!(output.text.contains("5/5"), "{}", output.text);
}
