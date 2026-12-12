//! The write tool: create or overwrite a file, creating parent directories.

use anyhow::Context;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tools::{Tool, ToolContext, ToolFuture, ToolOutput, parse_arguments, write_atomically};
use crate::types::ToolSpec;

#[derive(Debug, Deserialize)]
struct WriteArguments {
    path: String,
    content: String,
}

pub struct WriteTool;

impl Tool for WriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write".to_string(),
            brief: None,
            description: "Create or overwrite a file with the given content. Parent directories are created if needed. Use write only for new files or complete rewrites.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file to write (relative or absolute)" },
                    "content": { "type": "string", "description": "Content to write to the file" }
                },
                "required": ["path", "content"],
            }),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: WriteArguments = parse_arguments(arguments, "write")?;
            let absolute = context.resolve(&args.path);
            if let Some(parent) = absolute
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                tokio::fs::create_dir_all(parent)
                    .await
                    .with_context(|| format!("Could not create directory: {}", parent.display()))?;
            }
            let lock = context.file_lock(&absolute);
            let _guard = lock.lock().await;
            // A whole-file overwrite also takes the cross-process lease, so it
            // cannot land between another instance's read and replace.
            let _lease = crate::lock::acquire(&absolute).await?;
            write_atomically(absolute, args.content.into_bytes()).await?;
            Ok(ToolOutput::ok(format!(
                "Successfully wrote to {}",
                args.path
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn creates_parent_directories_and_writes() {
        let dir = crate::test_support::temp_dir("write");
        let context = ToolContext::new(dir.clone());
        let output = WriteTool
            .execute(
                &json!({ "path": "nested/dir/a.txt", "content": "hello" }),
                &context,
            )
            .await
            .unwrap();
        assert_eq!(output.text, "Successfully wrote to nested/dir/a.txt");
        assert_eq!(
            std::fs::read_to_string(dir.join("nested/dir/a.txt")).unwrap(),
            "hello"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn overwrites_existing_content() {
        let dir = crate::test_support::temp_dir("write-overwrite");
        std::fs::write(dir.join("a.txt"), "old").unwrap();
        let context = ToolContext::new(dir.clone());
        WriteTool
            .execute(&json!({ "path": "a.txt", "content": "new" }), &context)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
