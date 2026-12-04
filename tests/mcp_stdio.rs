//! End-to-end MCP stdio test against a Node script server.

use std::path::Path;
use std::process::Command;

use serde_json::json;
use wind_pi::mcp;
use wind_pi::tools::ToolContext;

const SERVER: &str = r#"
const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
const send = (message) => process.stdout.write(JSON.stringify(message) + '\n');
rl.on('line', (line) => {
  let request;
  try { request = JSON.parse(line); } catch { return; }
  if (request.method === 'initialize') {
    send({ jsonrpc: '2.0', id: request.id, result: { protocolVersion: '2025-06-18', capabilities: { tools: {} }, serverInfo: { name: 'mock', version: '1' } } });
  } else if (request.method === 'tools/list') {
    send({ jsonrpc: '2.0', id: request.id, result: { tools: [
      { name: 'echo', description: 'Echo the text', inputSchema: { type: 'object', properties: { text: { type: 'string' } }, required: ['text'] } },
    ] } });
  } else if (request.method === 'tools/call') {
    const args = request.params.arguments || {};
    send({ jsonrpc: '2.0', id: request.id, result: { content: [{ type: 'text', text: 'echo: ' + (args.text || '') }] } });
  } else if (request.id !== undefined) {
    send({ jsonrpc: '2.0', id: request.id, error: { code: -32601, message: 'unknown method' } });
  }
});
"#;

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[tokio::test]
async fn discovers_and_calls_a_mocked_server() {
    if !node_available() {
        eprintln!("node is not installed; skipping");
        return;
    }
    let config_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-tmp")
        .join(format!("mcp-stdio-{}", std::process::id()));
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("mcp.json"),
        serde_json::to_string(&json!({
            "mcpServers": {
                "mock": { "command": "node", "args": ["-e", SERVER] }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let loaded = mcp::load(Path::new("."), &config_dir, false).await;
    let (tools, warnings) = (loaded.tools, loaded.warnings);
    assert!(warnings.is_empty(), "warnings: {warnings:?}");
    assert_eq!(loaded.servers.len(), 1);
    assert_eq!(loaded.servers[0].tools, 1);
    assert!(loaded.servers[0].error.is_none());
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name(), "mcp__mock__echo");

    let context = ToolContext::new(config_dir.clone());
    let output = tools[0]
        .execute(&json!({ "text": "hi" }), &context)
        .await
        .unwrap();
    assert!(!output.is_error);
    assert_eq!(output.text, "echo: hi");

    let _ = std::fs::remove_dir_all(&config_dir);
}
