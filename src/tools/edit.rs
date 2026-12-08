//! The edit tool: exact text replacements that preserve each line's own
//! newline style, with a whitespace-tolerant fallback for near matches.

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ai::types::ToolSpec;
use crate::tools::{
    Tool, ToolContext, ToolFuture, ToolOutput, parse_arguments, write_atomically,
};

#[derive(Debug, Deserialize)]
struct EditArguments {
    path: String,
    edits: Vec<EditBlock>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditBlock {
    old_text: String,
    new_text: String,
}

pub struct EditTool;

impl Tool for EditTool {
    fn name(&self) -> &str {
        "edit"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit".to_string(),
            brief: None,
            description: "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file to edit (relative or absolute)" },
                    "edits": {
                        "type": "array",
                        "description": "One or more targeted replacements. Each edit is matched against the original file, not incrementally. Do not include overlapping or nested edits. If two changes touch the same block or nearby lines, merge them into one edit instead.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "oldText": { "type": "string", "description": "Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call." },
                                "newText": { "type": "string", "description": "Replacement text for this targeted edit." }
                            },
                            "required": ["oldText", "newText"],
                        },
                    },
                },
                "required": ["path", "edits"],
            }),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: EditArguments = parse_arguments(arguments, "edit")?;
            run_edit(&args, context).await
        })
    }
}

async fn run_edit(args: &EditArguments, context: &ToolContext) -> Result<ToolOutput> {
    let absolute = context.resolve(&args.path);
    let lock = context.file_lock(&absolute);
    let _guard = lock.lock().await;
    // The whole read-modify-write is also held across processes: without this
    // a second instance can rewrite the file between the read and the replace
    // and its change is silently lost.
    let _lease = crate::lock::acquire(&absolute).await?;

    let raw = crate::tools::read_text_file(&absolute).await?;
    let (bom, text) = split_bom(&raw);
    let index = TextIndex::new(text);
    let new_content = apply_edits(&args.path, text, &index, &args.edits)?;
    let diff = similar::TextDiff::from_lines(text, &new_content)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{}", args.path), &format!("b/{}", args.path))
        .to_string();
    write_atomically(absolute, format!("{bom}{new_content}").into_bytes()).await?;
    Ok(ToolOutput::ok(format!(
        "Successfully replaced {} block(s) in {}.",
        args.edits.len(),
        args.path
    ))
    .with_details(json!({ "replacements": args.edits.len(), "diff": diff })))
}

fn split_bom(text: &str) -> (&str, &str) {
    match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    }
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// The file indexed twice: a newline-normalized copy for matching and the byte
/// offsets needed to splice replacements back into the original text.
struct TextIndex {
    normalized: String,
    lines: Vec<Line>,
}

struct Line {
    raw_start: usize,
    norm_start: usize,
    len: usize,
    newline: &'static str,
}

impl TextIndex {
    fn new(text: &str) -> Self {
        let mut normalized = String::with_capacity(text.len());
        let mut lines = Vec::new();
        let mut raw_offset = 0;
        for segment in text.split_inclusive('\n') {
            let (content, newline) = if let Some(content) = segment.strip_suffix("\r\n") {
                (content, "\r\n")
            } else if let Some(content) = segment.strip_suffix('\n') {
                (content, "\n")
            } else {
                (segment, "")
            };
            lines.push(Line {
                raw_start: raw_offset,
                norm_start: normalized.len(),
                len: content.len(),
                newline,
            });
            normalized.push_str(content);
            if !newline.is_empty() {
                normalized.push('\n');
            }
            raw_offset += segment.len();
        }
        Self { normalized, lines }
    }

    /// Maps a normalized offset to the original text, and returns the newline
    /// style of the line it starts in.
    fn to_raw(&self, norm_offset: usize) -> (usize, &'static str) {
        let index = match self
            .lines
            .binary_search_by(|line| line.norm_start.cmp(&norm_offset))
        {
            Ok(index) => index,
            Err(0) => 0,
            Err(index) => index - 1,
        };
        let line = &self.lines[index];
        let column = (norm_offset - line.norm_start).min(line.len);
        (line.raw_start + column, line.newline)
    }

    /// Finds one region whose lines match `old` after trimming whitespace.
    /// Returns the normalized byte range, or `None` when not unique.
    fn fuzzy_find(&self, old: &str) -> Option<(usize, usize)> {
        let old_lines: Vec<&str> = old.lines().collect();
        if old_lines.is_empty() {
            return None;
        }
        let document: Vec<&str> = self.normalized.lines().collect();
        if old_lines.len() > document.len() {
            return None;
        }
        let mut region = None;
        for start in 0..=document.len() - old_lines.len() {
            let matches = old_lines
                .iter()
                .zip(&document[start..])
                .all(|(old_line, line)| old_line.trim() == line.trim());
            if !matches {
                continue;
            }
            if region.is_some() {
                return None;
            }
            region = Some(start);
        }
        let start = region?;
        let first = &self.lines[start];
        let last = &self.lines[start + old_lines.len() - 1];
        Some((first.norm_start, last.norm_start + last.len))
    }
}

struct Replacement {
    start: usize,
    end: usize,
    new_text: String,
    edit_index: usize,
}

fn apply_edits(
    path: &str,
    text: &str,
    index: &TextIndex,
    edits: &[EditBlock],
) -> Result<String> {
    for (edit_index, edit) in edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            bail!("edits[{edit_index}].oldText must not be empty in {path}");
        }
    }

    let mut replacements = Vec::with_capacity(edits.len());
    for (edit_index, edit) in edits.iter().enumerate() {
        let old_text = normalize_newlines(&edit.old_text);
        let new_text = normalize_newlines(&edit.new_text);

        let occurrences = index.normalized.match_indices(&old_text).count();
        let (start, end) = if occurrences == 1 {
            let start = index
                .normalized
                .find(&old_text)
                .expect("occurrence checked above");
            (start, start + old_text.len())
        } else if occurrences > 1 {
            bail!(
                "Found {occurrences} occurrences of edits[{edit_index}].oldText in {path}. Add more context to make it unique."
            );
        } else {
            match index.fuzzy_find(&old_text) {
                Some((start, end)) => (start, end),
                None => bail!(
                    "Could not find edits[{edit_index}].oldText in {path}. The exact text must match the file."
                ),
            }
        };

        replacements.push(Replacement {
            start,
            end,
            new_text,
            edit_index,
        });
    }

    replacements.sort_by_key(|replacement| replacement.start);
    for pair in replacements.windows(2) {
        if pair[0].end > pair[1].start {
            bail!(
                "edits[{}] and edits[{}] overlap in {path}. Merge them into one edit or target disjoint regions.",
                pair[0].edit_index,
                pair[1].edit_index
            );
        }
    }

    let mut result = text.to_string();
    for replacement in replacements.iter().rev() {
        let (raw_start, newline) = index.to_raw(replacement.start);
        let (raw_end, _) = index.to_raw(replacement.end);
        let new_text = if newline == "\r\n" {
            replacement.new_text.replace('\n', "\r\n")
        } else {
            replacement.new_text.clone()
        };
        result.replace_range(raw_start..raw_end, &new_text);
    }
    if result == text {
        bail!("No changes were made to {path}: the edit(s) produced identical content.");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(old_text: &str, new_text: &str) -> EditBlock {
        EditBlock {
            old_text: old_text.to_string(),
            new_text: new_text.to_string(),
        }
    }

    fn apply(text: &str, edits: &[EditBlock]) -> Result<String> {
        let index = TextIndex::new(text);
        apply_edits("a.txt", text, &index, edits)
    }

    #[test]
    fn applies_multiple_disjoint_edits() {
        let result = apply(
            "let x = 1;\nlet y = 2;\n",
            &[edit("let x = 1;", "let x = 10;"), edit("let y = 2;", "let y = 20;")],
        )
        .unwrap();
        assert_eq!(result, "let x = 10;\nlet y = 20;\n");
    }

    #[test]
    fn rejects_ambiguous_old_text() {
        let error = apply("x\nx\n", &[edit("x", "y")]).unwrap_err();
        assert!(error.to_string().contains("2 occurrences"));
    }

    #[test]
    fn rejects_missing_old_text() {
        let error = apply("abc", &[edit("zzz", "y")]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Could not find edits[0].oldText")
        );
    }

    #[test]
    fn rejects_overlapping_edits() {
        let error = apply("abcdef", &[edit("abc", "x"), edit("cde", "y")]).unwrap_err();
        assert!(error.to_string().contains("overlap"));
    }

    #[test]
    fn rejects_no_op_edits() {
        let error = apply("abc", &[edit("abc", "abc")]).unwrap_err();
        assert!(error.to_string().contains("No changes"));
    }

    #[test]
    fn preserves_crlf_and_mixed_line_endings() {
        let result = apply(
            "one\r\ntwo\nthree\r\n",
            &[edit("two", "TWO\ninserted")],
        )
        .unwrap();
        // Untouched lines keep their own endings; the replaced line uses its style.
        assert_eq!(result, "one\r\nTWO\ninserted\nthree\r\n");
    }

    #[test]
    fn new_text_follows_the_replaced_line_style() {
        let result = apply("one\r\ntwo\r\n", &[edit("two", "TWO\nthree")]).unwrap();
        assert_eq!(result, "one\r\nTWO\r\nthree\r\n");
    }

    #[test]
    fn falls_back_to_whitespace_insensitive_matching() {
        let result = apply(
            "fn main() {\n    let x = 1;\n}\n",
            &[edit("      let x = 1;", "    let x = 2;")],
        )
        .unwrap();
        assert_eq!(result, "fn main() {\n    let x = 2;\n}\n");
    }

    #[test]
    fn fuzzy_match_must_be_unique() {
        let error = apply("a\n  x\nb\n  x\n", &[edit("x", "y")]).unwrap_err();
        assert!(error.to_string().contains("occurrences"));
    }

    #[tokio::test]
    async fn preserves_bom_and_crlf_on_disk() {
        let dir = crate::test_support::temp_dir("edit");
        let file = dir.join("a.txt");
        std::fs::write(&file, "\u{feff}one\r\ntwo\r\n").unwrap();
        let context = ToolContext::new(dir.clone());
        let args = EditArguments {
            path: "a.txt".to_string(),
            edits: vec![edit("two", "TWO\nthree")],
        };
        run_edit(&args, &context).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "\u{feff}one\r\nTWO\r\nthree\r\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
