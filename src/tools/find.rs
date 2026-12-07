//! The find tool: glob search for file paths.

use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ai::types::ToolSpec;
use crate::tools::glob::PathGlob;
use crate::tools::walk::walk_files;
use crate::tools::{Tool, ToolContext, ToolFuture, ToolOutput, parse_arguments};

const DEFAULT_LIMIT: usize = 1_000;

#[derive(Debug, Deserialize)]
struct FindArguments {
    pattern: String,
    path: Option<String>,
    limit: Option<usize>,
}

pub struct FindTool;

impl Tool for FindTool {
    fn name(&self) -> &str {
        "find"
    }

    fn risk(&self) -> crate::risk::RiskLevel {
        crate::risk::RiskLevel::Low
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "find".to_string(),
            brief: None,
            description: format!(
                "Search for files by glob pattern. Returns matching file paths relative to the search \
                 directory. Skips .git, node_modules, target, and similar directories. Output is \
                 truncated to {DEFAULT_LIMIT} results."
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Glob pattern relative to the search directory, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"
                    },
                    "path": { "type": "string", "description": "Directory to search in (default: current directory)" },
                    "limit": { "type": "number", "description": "Maximum number of results (default: 1000)" }
                },
                "required": ["pattern"]
            }),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: FindArguments = parse_arguments(arguments, "find")?;
            let root = context.resolve(args.path.as_deref().unwrap_or("."));
            if !root.is_dir() {
                bail!("Not a directory: {}", root.display());
            }
            let glob = PathGlob::new(&args.pattern)?;
            let limit = args.limit.unwrap_or(DEFAULT_LIMIT);
            let results = tokio::task::spawn_blocking(move || {
                let mut results = Vec::new();
                walk_files(&root, &mut |_absolute, relative| {
                    if results.len() < limit && glob.is_match(relative) {
                        results.push(relative.to_string());
                    }
                });
                results
            })
            .await
            .context("find task failed")?;

            if results.is_empty() {
                return Ok(ToolOutput::ok("No files found"));
            }
            let matches = results.len();
            Ok(ToolOutput::ok(results.join("\n")).with_details(json!({
                "matches": matches,
                "truncated": matches >= limit,
            })))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn finds_files_by_glob() {
        let dir = crate::test_support::temp_dir("find");
        std::fs::create_dir_all(dir.join("src/deep")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "").unwrap();
        std::fs::write(dir.join("src/deep/lib.rs"), "").unwrap();
        std::fs::write(dir.join("README.md"), "").unwrap();
        let context = ToolContext::new(dir.clone());

        let output = FindTool
            .execute(&json!({ "pattern": "**/*.rs" }), &context)
            .await
            .unwrap();
        assert_eq!(output.text, "src/deep/lib.rs\nsrc/main.rs");

        let output = FindTool
            .execute(&json!({ "pattern": "*.md" }), &context)
            .await
            .unwrap();
        assert_eq!(output.text, "README.md");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn skips_ignored_directories() {
        let dir = crate::test_support::temp_dir("find-ignored");
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::write(dir.join("node_modules/pkg/a.js"), "").unwrap();
        std::fs::write(dir.join("a.js"), "").unwrap();
        let context = ToolContext::new(dir.clone());
        let output = FindTool
            .execute(&json!({ "pattern": "*.js" }), &context)
            .await
            .unwrap();
        assert_eq!(output.text, "a.js");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
