//! The read tool: inspect file contents with offset/limit and truncation notices.

use anyhow::{Context, Result, bail};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tools::truncate::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, format_size, truncate_head,
};
use crate::tools::{Tool, ToolContext, ToolFuture, ToolOutput, parse_arguments};
use crate::types::{Image, ToolSpec};

/// Files above this size are refused; bash with head/sed handles them.
const MAX_READ_BYTES: u64 = 10 * 1024 * 1024;
/// Images above this size are refused.
const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct ReadArguments {
    path: String,
    offset: Option<i64>,
    limit: Option<i64>,
}

pub struct ReadTool;

impl Tool for ReadTool {
    fn name(&self) -> &str {
        "read"
    }

    fn risk(&self) -> crate::risk::RiskLevel {
        crate::risk::RiskLevel::Low
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read".to_string(),
            brief: None,
            description: format!(
                "Read the contents of a text file. Output is truncated to {DEFAULT_MAX_LINES} lines or {}KB \
                 (whichever is hit first). Use offset/limit for large files. When you need the full file, \
                 continue with offset until complete.",
                DEFAULT_MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file to read (relative or absolute)" },
                    "offset": { "type": "number", "description": "Line number to start reading from (1-indexed)" },
                    "limit": { "type": "number", "description": "Maximum number of lines to read" }
                },
                "required": ["path"],
            }),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: ReadArguments = parse_arguments(arguments, "read")?;
            run_read(&args, context).await
        })
    }
}

async fn run_read(args: &ReadArguments, context: &ToolContext) -> Result<ToolOutput> {
    if matches!(args.offset, Some(offset) if offset < 1) {
        bail!("offset must be a positive line number");
    }
    if matches!(args.limit, Some(limit) if limit < 0) {
        bail!("limit must not be negative");
    }

    let absolute = context.resolve(&args.path);
    if let Some(mime) = crate::input::image_mime(&args.path) {
        let metadata = tokio::fs::metadata(&absolute)
            .await
            .with_context(|| format!("Could not read file: {}", args.path))?;
        if metadata.len() > MAX_IMAGE_BYTES {
            bail!(
                "Image is too large to read ({} bytes); the limit is {} bytes",
                metadata.len(),
                MAX_IMAGE_BYTES
            );
        }
        let bytes = tokio::fs::read(&absolute)
            .await
            .with_context(|| format!("Could not read file: {}", args.path))?;
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        return Ok(
            ToolOutput::ok(format!("Read image file [{mime}] (image attached)")).with_images(vec![
                Image {
                    data,
                    mime_type: mime.to_string(),
                },
            ]),
        );
    }
    let metadata = tokio::fs::metadata(&absolute)
        .await
        .with_context(|| format!("Could not read file: {}", args.path))?;
    if metadata.len() > MAX_READ_BYTES {
        bail!(
            "File is too large to read ({}); use bash with head/sed to inspect it",
            crate::tools::truncate::format_size(metadata.len() as usize)
        );
    }
    let raw = crate::tools::read_text_file(&absolute).await?;
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let lines: Vec<&str> = text.split('\n').collect();
    let total_lines = lines.len();

    let start = args.offset.map_or(0, |offset| offset as usize - 1);
    if start >= total_lines {
        bail!(
            "Offset {} is beyond end of file ({} lines total)",
            args.offset.unwrap_or(0),
            total_lines
        );
    }
    let end = match args.limit {
        Some(limit) => (start + limit as usize).min(total_lines),
        None => total_lines,
    };
    let selected = lines[start..end].join("\n");
    let truncation = truncate_head(&selected, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);

    let start_display = start + 1;
    let text = if truncation.first_line_exceeds_limit {
        format!(
            "[Line {start_display} is {}, exceeds {} limit. Use bash: sed -n '{start_display}p' {} | head -c {}]",
            format_size(truncation.first_line_bytes),
            format_size(DEFAULT_MAX_BYTES),
            args.path,
            DEFAULT_MAX_BYTES
        )
    } else if truncation.truncated {
        let end_display = start_display + truncation.output_lines - 1;
        let next_offset = end_display + 1;
        let size_note = match truncation.truncated_by {
            Some(TruncatedBy::Bytes) => format!(" ({} limit)", format_size(DEFAULT_MAX_BYTES)),
            _ => String::new(),
        };
        format!(
            "{}\n\n[Showing lines {start_display}-{end_display} of {total_lines}{size_note}. Use offset={next_offset} to continue.]",
            truncation.content
        )
    } else if end < total_lines {
        let remaining = total_lines - end;
        format!(
            "{}\n\n[{remaining} more lines in file. Use offset={} to continue.]",
            truncation.content,
            end + 1
        )
    } else {
        truncation.content
    };

    Ok(ToolOutput::ok(text).with_details(json!({
        "total_lines": total_lines,
        "output_lines": if truncation.first_line_exceeds_limit { 0 } else { truncation.output_lines },
        "truncated": truncation.truncated,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn temp_dir(name: &str) -> PathBuf {
        crate::test_support::temp_dir(&format!("read-{name}"))
    }

    async fn read(
        dir: &Path,
        path: &str,
        offset: Option<i64>,
        limit: Option<i64>,
    ) -> Result<ToolOutput> {
        let context = ToolContext::new(dir.to_path_buf());
        let args: ReadArguments = parse_arguments(
            &json!({
                "path": path,
                "offset": offset,
                "limit": limit,
            }),
            "read",
        )?;
        run_read(&args, &context).await
    }

    #[tokio::test]
    async fn returns_file_text() {
        let dir = temp_dir("plain");
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree").unwrap();
        let output = read(&dir, "a.txt", None, None).await.unwrap();
        assert_eq!(output.text, "one\ntwo\nthree");
    }

    #[tokio::test]
    async fn honors_offset_and_limit() {
        let dir = temp_dir("range");
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\nfour").unwrap();
        let output = read(&dir, "a.txt", Some(2), Some(2)).await.unwrap();
        assert_eq!(
            output.text,
            "two\nthree\n\n[1 more lines in file. Use offset=4 to continue.]"
        );
    }

    #[tokio::test]
    async fn rejects_an_offset_past_the_end() {
        let dir = temp_dir("offset");
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        let error = read(&dir, "a.txt", Some(5), None).await.unwrap_err();
        assert!(error.to_string().contains("beyond end of file"));
    }

    #[tokio::test]
    async fn returns_image_attachments() {
        let dir = temp_dir("image");
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(dir.join("pixel.png"), png).unwrap();
        let output = read(&dir, "pixel.png", None, None).await.unwrap();
        assert_eq!(output.images.len(), 1);
        assert_eq!(output.images[0].mime_type, "image/png");
        assert!(output.text.contains("Read image file"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
