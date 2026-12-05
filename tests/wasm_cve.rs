//! CVE disk index end-to-end test.

use std::path::{Path, PathBuf};

use serde_json::json;
use wind_pi::tools::{ToolContext, ToolRegistry};
use wind_pi::wasm::{Scope, load_components, RiskLevel};

fn work_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("wasm-cve-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn cve_scan_reads_disk_index() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/dist/components/wt.cve.wasm");
    let index = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../windtoolkit-wit/plugins/wt-cve/data/cve_index.json.gz");
    if !source.is_file() || !index.is_file() {
        return;
    }
    let components = work_dir().join("components");
    let db = work_dir().join("db");
    std::fs::create_dir_all(&components).unwrap();
    std::fs::create_dir_all(db.join("cve")).unwrap();
    std::fs::copy(&source, components.join("wt.cve.wasm")).unwrap();
    std::fs::copy(&index, db.join("cve/cve_index.json.gz")).unwrap();
    let registry = ToolRegistry::new(load_components(
        &components,
        work_dir(),
        &Scope {
            read_roots: vec![db],
            ..Scope::default()
        },
        RiskLevel::Medium,
    ));
    let output = registry
        .execute(
            "cve_scan",
            &json!({"product": "apache", "version": "2.4.49", "max_results": 10}),
            &ToolContext::new("."),
        )
        .await;
    assert!(!output.is_error, "{}", output.text);
    let details = output.details.as_ref().expect("cve details").to_string();
    assert!(details.contains("CVE-2021-41773"), "{details}");
}
