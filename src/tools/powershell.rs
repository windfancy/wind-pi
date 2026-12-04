//! The powershell tool: run a PowerShell command on Windows.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::ai::types::ToolSpec;
use crate::tools::bash::{Shell, run_shell};
use crate::tools::{Tool, ToolContext, ToolFuture, parse_arguments};

#[derive(Debug, Deserialize)]
struct PowerShellArguments {
    command: String,
    timeout: Option<f64>,
}

pub struct PowerShellTool {
    shell: Shell,
}

impl Default for PowerShellTool {
    fn default() -> Self {
        Self {
            shell: Shell::powershell(),
        }
    }
}

impl Tool for PowerShellTool {
    fn name(&self) -> &str {
        "powershell"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "powershell".to_string(),
            brief: None,
            description: "Execute a PowerShell command in the current working directory. Returns stdout \
                          and stderr, truncated to the last 2000 lines or 50KB. Optionally provide a \
                          timeout in seconds."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "PowerShell command to execute" },
                    "timeout": { "type": "number", "description": "Timeout in seconds (optional, no default timeout)" }
                },
                "required": ["command"]
            }),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: PowerShellArguments = parse_arguments(arguments, "powershell")?;
            run_shell(&self.shell, &args.command, args.timeout, context).await
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runs_a_powershell_command() {
        let dir = crate::test_support::temp_dir("powershell");
        let context = ToolContext::new(dir.clone());
        let output = PowerShellTool::default()
            .execute(&json!({ "command": "Write-Output hello" }), &context)
            .await
            .unwrap();
        assert!(!output.is_error, "output: {}", output.text);
        assert!(output.text.contains("hello"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
