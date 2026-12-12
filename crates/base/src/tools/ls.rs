//! The ls tool: list one directory, directories suffixed with `/`.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tools::{Tool, ToolContext, ToolFuture, ToolOutput, parse_arguments};
use crate::types::ToolSpec;

const DEFAULT_LIMIT: usize = 500;

#[derive(Debug, Deserialize)]
struct LsArguments {
    path: Option<String>,
    limit: Option<usize>,
}

pub struct LsTool;

impl Tool for LsTool {
    fn name(&self) -> &str {
        "ls"
    }

    fn risk(&self) -> crate::risk::RiskLevel {
        crate::risk::RiskLevel::Low
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ls".to_string(),
            brief: None,
            description: format!(
                "List directory contents. Returns entries sorted alphabetically, with '/' suffix for \
                 directories. Includes dotfiles. Output is truncated to {DEFAULT_LIMIT} entries."
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory to list (default: current directory)" },
                    "limit": { "type": "number", "description": "Maximum number of entries to return (default: 500)" }
                }
            }),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: LsArguments = parse_arguments(arguments, "ls")?;
            let directory = context.resolve(args.path.as_deref().unwrap_or("."));
            let limit = args.limit.unwrap_or(DEFAULT_LIMIT);
            let (entries, total) =
                tokio::task::spawn_blocking(move || list_directory(&directory, limit))
                    .await
                    .context("directory listing task failed")??;
            if entries.is_empty() {
                return Ok(ToolOutput::ok("(empty directory)"));
            }
            Ok(ToolOutput::ok(entries.join("\n")).with_details(json!({
                "entries": total,
                "shown": entries.len(),
                "truncated": total > entries.len(),
            })))
        })
    }
}

fn list_directory(directory: &std::path::Path, limit: usize) -> Result<(Vec<String>, usize)> {
    let metadata = std::fs::metadata(directory)
        .with_context(|| format!("Could not open directory: {}", directory.display()))?;
    if !metadata.is_dir() {
        bail!("Not a directory: {}", directory.display());
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(directory)
        .with_context(|| format!("Could not read directory: {}", directory.display()))?
    {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let file_type = entry.file_type()?;
        entries.push(if file_type.is_dir() {
            format!("{name}/")
        } else {
            name
        });
    }
    entries.sort();
    let total = entries.len();
    entries.truncate(limit);
    Ok((entries, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lists_sorted_with_directory_suffix() {
        let dir = crate::test_support::temp_dir("ls");
        std::fs::write(dir.join("b.txt"), "").unwrap();
        std::fs::create_dir(dir.join("a")).unwrap();
        let context = ToolContext::new(dir.clone());
        let output = LsTool
            .execute(&json!({ "path": "." }), &context)
            .await
            .unwrap();
        assert_eq!(output.text, "a/\nb.txt");
        assert_eq!(output.details.unwrap()["entries"], 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
