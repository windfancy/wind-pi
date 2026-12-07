//! The grep tool: regex or literal search across text files.

use std::path::Path;

use anyhow::{Context, bail};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ai::types::ToolSpec;
use crate::tools::glob::PathGlob;
use crate::tools::walk::walk_files;
use crate::tools::{Tool, ToolContext, ToolFuture, ToolOutput, parse_arguments};

const DEFAULT_LIMIT: usize = 500;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 500;

#[derive(Debug, Deserialize)]
struct GrepArguments {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(rename = "ignoreCase")]
    ignore_case: Option<bool>,
    literal: Option<bool>,
    limit: Option<usize>,
}

pub struct GrepTool;

impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn risk(&self) -> crate::risk::RiskLevel {
        crate::risk::RiskLevel::Low
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "grep".to_string(),
            brief: None,
            description: format!(
                "Search file contents with a regex (or a literal string). Returns `path:line: text`. \
                 Skips binary files, files over 2MB, and .git/node_modules/target-style directories. \
                 Output is truncated to {DEFAULT_LIMIT} matches."
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Search pattern (regex or literal string)" },
                    "path": { "type": "string", "description": "Directory or file to search (default: current directory)" },
                    "glob": { "type": "string", "description": "Filter files by glob pattern relative to path, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth" },
                    "ignoreCase": { "type": "boolean", "description": "Case-insensitive search (default: false)" },
                    "literal": { "type": "boolean", "description": "Treat pattern as literal string instead of regex (default: false)" },
                    "limit": { "type": "number", "description": "Maximum number of matches (default: 500)" }
                },
                "required": ["pattern"]
            }),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: GrepArguments = parse_arguments(arguments, "grep")?;
            let root = context.resolve(args.path.as_deref().unwrap_or("."));
            if !root.exists() {
                bail!("Path does not exist: {}", root.display());
            }
            let pattern = if args.literal.unwrap_or(false) {
                regex::escape(&args.pattern)
            } else {
                args.pattern.clone()
            };
            let regex = RegexBuilder::new(&pattern)
                .case_insensitive(args.ignore_case.unwrap_or(false))
                .build()
                .with_context(|| format!("invalid regex pattern: {}", args.pattern))?;
            let glob = args.glob.as_deref().map(PathGlob::new).transpose()?;
            let limit = args.limit.unwrap_or(DEFAULT_LIMIT);

            let results = tokio::task::spawn_blocking(move || {
                let mut results = Vec::new();
                if root.is_file() {
                    search_file(&root, &file_label(&root), &regex, limit, &mut results);
                } else {
                    walk_files(&root, &mut |absolute, relative| {
                        if results.len() >= limit {
                            return;
                        }
                        if let Some(glob) = &glob
                            && !glob.is_match(relative) {
                                return;
                            }
                        search_file(absolute, relative, &regex, limit, &mut results);
                    });
                }
                results
            })
            .await
            .context("grep task failed")?;

            if results.is_empty() {
                return Ok(ToolOutput::ok("No matches found"));
            }
            let matches = results.len();
            Ok(ToolOutput::ok(results.join("\n")).with_details(json!({
                "matches": matches,
                "truncated": matches >= limit,
            })))
        })
    }
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn search_file(
    path: &Path,
    relative: &str,
    regex: &Regex,
    limit: usize,
    results: &mut Vec<String>,
) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    if metadata.len() > MAX_FILE_BYTES {
        return;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    if bytes.contains(&0) {
        return;
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return;
    };
    for (index, line) in text.lines().enumerate() {
        if results.len() >= limit {
            return;
        }
        if regex.is_match(line) {
            results.push(format!(
                "{relative}:{}: {}",
                index + 1,
                truncate_line(line)
            ));
        }
    }
}

fn truncate_line(line: &str) -> String {
    if line.chars().count() <= MAX_LINE_CHARS {
        return line.to_string();
    }
    let truncated: String = line.chars().take(MAX_LINE_CHARS).collect();
    format!("{truncated}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn finds_matching_lines_with_numbers() {
        let dir = crate::test_support::temp_dir("grep");
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(dir.join("b.rs"), "two\n").unwrap();
        let context = ToolContext::new(dir.clone());
        let output = GrepTool
            .execute(&json!({ "pattern": "two" }), &context)
            .await
            .unwrap();
        assert!(output.text.contains("a.txt:2: two"));
        assert!(output.text.contains("b.rs:1: two"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn supports_glob_and_case_insensitive() {
        let dir = crate::test_support::temp_dir("grep-glob");
        std::fs::write(dir.join("a.txt"), "Hello\n").unwrap();
        std::fs::write(dir.join("b.rs"), "hello\n").unwrap();
        let context = ToolContext::new(dir.clone());
        let output = GrepTool
            .execute(
                &json!({ "pattern": "hello", "glob": "*.rs", "ignoreCase": true }),
                &context,
            )
            .await
            .unwrap();
        assert_eq!(output.text, "b.rs:1: hello");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rejects_invalid_regex() {
        let dir = crate::test_support::temp_dir("grep-invalid");
        let context = ToolContext::new(dir.clone());
        let error = GrepTool
            .execute(&json!({ "pattern": "(" }), &context)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("invalid regex"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
