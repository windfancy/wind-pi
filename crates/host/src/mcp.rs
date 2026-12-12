//! Minimal MCP (Model Context Protocol) stdio client.
//!
//! Reads `mcpServers` from `<agent-dir>/mcp.json` and, when the project is
//! trusted, `<cwd>/.wind-pi/mcp.json`. Each server's tools become
//! `mcp__<server>__<tool>`. A server that fails to start or answer is reported
//! as a warning and never blocks the run.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use wind_pi_base::risk::RiskLevel;
use wind_pi_base::tools::{Tool, ToolContext, ToolFuture, ToolOutput};
use wind_pi_base::types::ToolSpec;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

/// One `mcpServers` entry.
#[derive(Debug, Clone, Deserialize)]
struct ServerConfig {
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    enabled: bool,
    /// Authorization level for this server's tools.
    ///
    /// An MCP server is arbitrary local code, so `high` is the honest setting;
    /// `medium` (the default) keeps servers working exactly as before, since
    /// that matches the default `--allow-risk`.
    #[serde(default)]
    risk: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
struct McpFile {
    #[serde(default, rename = "mcpServers")]
    servers: BTreeMap<String, ServerConfig>,
}

/// One configured server, as reported to `/mcp`.
#[derive(Debug, Clone)]
pub struct ServerReport {
    pub name: String,
    pub enabled: bool,
    /// Tools the server listed; 0 when it is disabled or failed.
    pub tools: usize,
    /// Why the server is unavailable, when it failed.
    pub error: Option<String>,
}

/// Everything one MCP startup produced.
pub struct Loaded {
    pub tools: Vec<Box<dyn Tool>>,
    pub warnings: Vec<String>,
    pub servers: Vec<ServerReport>,
}

/// Loads and connects every configured server, returning its tools, warnings,
/// and one report per configured server for `/mcp`.
pub async fn load(cwd: &Path, config_dir: &Path, project: bool) -> Loaded {
    let mut warnings = Vec::new();
    let mut servers = read_servers(&config_dir.join("mcp.json"), &mut warnings);
    if project {
        for (name, config) in read_servers(&cwd.join(".wind-pi").join("mcp.json"), &mut warnings) {
            servers.insert(name, config);
        }
    }
    let mut tools: Vec<Box<dyn Tool>> = Vec::new();
    let mut reports = Vec::new();
    for (name, config) in servers {
        if !config.enabled {
            reports.push(ServerReport {
                name,
                enabled: false,
                tools: 0,
                error: None,
            });
            continue;
        }
        if config.command.trim().is_empty() {
            let error = "missing command".to_string();
            warnings.push(format!("mcp server {name}: {error}"));
            reports.push(ServerReport {
                name,
                enabled: true,
                tools: 0,
                error: Some(error),
            });
            continue;
        }
        let risk = match config.risk.as_deref() {
            None => RiskLevel::Medium,
            Some(text) => RiskLevel::parse(text).unwrap_or_else(|| {
                warnings.push(format!(
                    "mcp server {name}: unknown risk {text}, using medium"
                ));
                RiskLevel::Medium
            }),
        };
        match Client::start(&name, &config).await {
            Ok(client) => {
                let client = Arc::new(Mutex::new(client));
                let listed = match tokio::time::timeout(REQUEST_TIMEOUT, async {
                    client.lock().await.request("tools/list", json!({})).await
                })
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(anyhow::anyhow!("tools/list timed out")),
                };
                match listed {
                    Ok(result) => {
                        let mut count = 0;
                        for (tool_name, description, schema) in parse_tool_list(&result) {
                            count += 1;
                            tools.push(Box::new(McpTool {
                                name: provider_name(&name, &tool_name),
                                server: name.clone(),
                                tool: tool_name,
                                description,
                                schema,
                                risk,
                                client: client.clone(),
                            }));
                        }
                        reports.push(ServerReport {
                            name,
                            enabled: true,
                            tools: count,
                            error: None,
                        });
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        warnings.push(format!("mcp server {name}: {message}"));
                        reports.push(ServerReport {
                            name,
                            enabled: true,
                            tools: 0,
                            error: Some(message),
                        });
                    }
                }
            }
            Err(error) => {
                let message = format!("{error:#}");
                warnings.push(format!("mcp server {name}: {message}"));
                reports.push(ServerReport {
                    name,
                    enabled: true,
                    tools: 0,
                    error: Some(message),
                });
            }
        }
    }
    Loaded {
        tools,
        warnings,
        servers: reports,
    }
}

/// Reads one config file; a missing or broken file contributes nothing.
fn read_servers(path: &Path, warnings: &mut Vec<String>) -> BTreeMap<String, ServerConfig> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    match serde_json::from_str::<McpFile>(&text) {
        Ok(file) => file.servers,
        Err(error) => {
            warnings.push(format!("could not parse {}: {error}", path.display()));
            BTreeMap::new()
        }
    }
}

/// `tools/list` entries as (name, description, input schema).
fn parse_tool_list(result: &Value) -> Vec<(String, String, Value)> {
    result
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| {
                    let name = tool.get("name").and_then(Value::as_str)?;
                    let description = tool
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let schema = tool
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "object" }));
                    Some((name.to_string(), description.to_string(), schema))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Provider-safe tool name: `mcp__<server>__<tool>`, characters outside
/// `[A-Za-z0-9_]` replaced and the whole name capped at 64 characters.
fn provider_name(server: &str, tool: &str) -> String {
    let mut name: String = format!("mcp__{server}__{tool}")
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect();
    name.truncate(64);
    name
}

/// A JSON-RPC client bound to one server process.
struct Client {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    async fn start(name: &str, config: &ServerConfig) -> Result<Self> {
        let mut command = Command::new(&config.command);
        command
            .args(&config.args)
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .with_context(|| format!("could not start {name}"))?;
        let stdin = child.stdin.take().context("server has no stdin")?;
        let stdout = child.stdout.take().context("server has no stdout")?;
        let mut client = Self {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        };
        let initialized = tokio::time::timeout(
            STARTUP_TIMEOUT,
            client.request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "wind-pi", "version": env!("CARGO_PKG_VERSION") },
                }),
            ),
        )
        .await
        .context("initialize timed out")??;
        let _ = initialized;
        client
            .notify("notifications/initialized", json!({}))
            .await?;
        Ok(client)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.send(&request).await?;
        loop {
            let mut line = String::new();
            let read = tokio::time::timeout(REQUEST_TIMEOUT, self.stdout.read_line(&mut line))
                .await
                .context("server did not answer")??;
            if read == 0 {
                bail!("server closed its output");
            }
            if line.trim().is_empty() {
                continue;
            }
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                bail!("{}", error);
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    async fn send(&mut self, message: &Value) -> Result<()> {
        let mut line = serde_json::to_string(message).context("could not encode a request")?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .context("could not write to the server")?;
        self.stdin
            .flush()
            .await
            .context("could not flush the request")
    }
}

/// One remote tool, callable by the model.
struct McpTool {
    name: String,
    server: String,
    tool: String,
    description: String,
    schema: Value,
    risk: RiskLevel,
    client: Arc<Mutex<Client>>,
}

impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn risk(&self) -> RiskLevel {
        self.risk
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            brief: None,
            description: format!(
                "{}\n\nMCP tool {} from server {}.",
                self.description.trim(),
                self.tool,
                self.server
            ),
            parameters: self.schema.clone(),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, _context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let params = json!({ "name": self.tool, "arguments": arguments });
            let result = {
                let mut client = self.client.lock().await;
                tokio::time::timeout(REQUEST_TIMEOUT, client.request("tools/call", params))
                    .await
                    .map_err(|_| anyhow::anyhow!("tool call timed out"))??
            };
            Ok(tool_output(&result))
        })
    }
}

/// Joins the text blocks of a `tools/call` result; `isError` marks failures.
fn tool_output(result: &Value) -> ToolOutput {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| match block.get("type").and_then(Value::as_str) {
                    Some("text") => block
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    Some("resource") => block
                        .get("resource")
                        .and_then(|resource| resource.get("text"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let text = if text.is_empty() {
        result.to_string()
    } else {
        text
    };
    if is_error {
        ToolOutput::error(text)
    } else {
        ToolOutput::ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_provider_safe() {
        assert_eq!(
            provider_name("filesystem", "read_file"),
            "mcp__filesystem__read_file"
        );
        assert_eq!(
            provider_name("my server", "read.file"),
            "mcp__my_server__read_file"
        );
    }

    #[test]
    fn parses_tool_lists() {
        let result = json!({
            "tools": [
                { "name": "read_file", "description": "Read a file", "inputSchema": { "type": "object" } },
                { "name": "no_schema" }
            ]
        });
        let tools = parse_tool_list(&result);
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].0, "read_file");
        assert_eq!(tools[0].1, "Read a file");
        assert_eq!(tools[1].2, json!({ "type": "object" }));
    }

    #[test]
    fn reads_config_files_and_reports_broken_ones() {
        let dir = crate::test_support::temp_dir("mcp-config");
        let path = dir.join("mcp.json");
        std::fs::write(
            &path,
            r#"{"mcpServers":{"fs":{"command":"npx","args":["-y","server"],"env":{"A":"1"}}}}"#,
        )
        .unwrap();
        let mut warnings = Vec::new();
        let servers = read_servers(&path, &mut warnings);
        assert!(warnings.is_empty());
        assert_eq!(servers["fs"].command, "npx");
        assert_eq!(servers["fs"].args, vec!["-y", "server"]);
        assert_eq!(servers["fs"].env["A"], "1");
        assert!(servers["fs"].enabled);

        std::fs::write(&path, "{not json").unwrap();
        let servers = read_servers(&path, &mut warnings);
        assert!(servers.is_empty());
        assert_eq!(warnings.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_text_and_error_results() {
        let ok = tool_output(&json!({
            "content": [{ "type": "text", "text": "line one" }, { "type": "text", "text": "line two" }]
        }));
        assert!(!ok.is_error);
        assert_eq!(ok.text, "line one\nline two");

        let failed = tool_output(&json!({
            "isError": true,
            "content": [{ "type": "text", "text": "boom" }]
        }));
        assert!(failed.is_error);
        assert_eq!(failed.text, "boom");
    }
}
