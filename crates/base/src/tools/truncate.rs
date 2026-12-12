//! Output truncation shared by the read and bash tools.

pub const DEFAULT_MAX_LINES: usize = 2000;
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;

/// Which cap ended a truncation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruncatedBy {
    Lines,
    Bytes,
}

/// A truncated text block plus what was cut off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Truncation {
    pub content: String,
    pub truncated: bool,
    pub truncated_by: Option<TruncatedBy>,
    pub output_lines: usize,
    pub total_lines: usize,
    pub first_line_exceeds_limit: bool,
    pub first_line_bytes: usize,
}

/// Keeps the first lines that fit both caps.
pub fn truncate_head(text: &str, max_lines: usize, max_bytes: usize) -> Truncation {
    let lines: Vec<&str> = text.split('\n').collect();
    let total_lines = lines.len();
    let first_line_bytes = lines.first().map_or(0, |line| line.len());
    if first_line_bytes > max_bytes {
        return Truncation {
            content: String::new(),
            truncated: true,
            truncated_by: Some(TruncatedBy::Bytes),
            output_lines: 0,
            total_lines,
            first_line_exceeds_limit: true,
            first_line_bytes,
        };
    }

    let mut selected: Vec<&str> = Vec::new();
    let mut bytes = 0;
    let mut hit_bytes = false;
    for line in &lines {
        if selected.len() == max_lines {
            break;
        }
        let next = bytes + line.len() + usize::from(!selected.is_empty());
        if !selected.is_empty() && next > max_bytes {
            hit_bytes = true;
            break;
        }
        bytes = next;
        selected.push(line);
    }

    let truncated = selected.len() < total_lines;
    let truncated_by = if !truncated {
        None
    } else if hit_bytes {
        Some(TruncatedBy::Bytes)
    } else {
        Some(TruncatedBy::Lines)
    };
    Truncation {
        content: selected.join("\n"),
        truncated,
        truncated_by,
        output_lines: selected.len(),
        total_lines,
        first_line_exceeds_limit: false,
        first_line_bytes,
    }
}

/// Keeps the last lines that fit both caps.
pub fn truncate_tail(text: &str, max_lines: usize, max_bytes: usize) -> Truncation {
    let lines: Vec<&str> = text.split('\n').collect();
    let total_lines = lines.len();

    let mut selected: Vec<&str> = Vec::new();
    let mut bytes = 0;
    let mut hit_bytes = false;
    for line in lines.iter().rev() {
        if selected.len() == max_lines {
            break;
        }
        let next = bytes + line.len() + usize::from(!selected.is_empty());
        if !selected.is_empty() && next > max_bytes {
            hit_bytes = true;
            break;
        }
        bytes = next;
        selected.push(line);
    }
    selected.reverse();

    let truncated = selected.len() < total_lines;
    Truncation {
        content: selected.join("\n"),
        truncated,
        truncated_by: if !truncated {
            None
        } else if hit_bytes {
            Some(TruncatedBy::Bytes)
        } else {
            Some(TruncatedBy::Lines)
        },
        output_lines: selected.len(),
        total_lines,
        first_line_exceeds_limit: false,
        first_line_bytes: lines.first().map_or(0, |line| line.len()),
    }
}

/// Compact byte size for prompts and notices, e.g. `50KB` or `1.5KB`.
pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let kib = bytes as f64 / 1024.0;
    if bytes.is_multiple_of(1024) {
        format!("{}KB", bytes / 1024)
    } else {
        format!("{kib:.1}KB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_keeps_leading_lines_under_both_caps() {
        let result = truncate_head("a\nbb\nccc", 2, 1024);
        assert_eq!(result.content, "a\nbb");
        assert_eq!(result.output_lines, 2);
        assert_eq!(result.total_lines, 3);
        assert_eq!(result.truncated_by, Some(TruncatedBy::Lines));
    }

    #[test]
    fn head_reports_a_single_oversized_line() {
        let result = truncate_head("0123456789", 10, 4);
        assert!(result.first_line_exceeds_limit);
        assert_eq!(result.first_line_bytes, 10);
        assert_eq!(result.content, "");
    }

    #[test]
    fn tail_keeps_trailing_lines() {
        let result = truncate_tail("a\nbb\nccc", 2, 1024);
        assert_eq!(result.content, "bb\nccc");
        assert_eq!(result.total_lines, 3);
    }

    #[test]
    fn tail_counts_bytes_including_newlines() {
        let result = truncate_tail("aaaa\nbbbb\ncccc", 10, 11);
        assert_eq!(result.content, "bbbb\ncccc");
        assert_eq!(result.truncated_by, Some(TruncatedBy::Bytes));
    }

    #[test]
    fn empty_text_is_one_empty_line() {
        let result = truncate_head("", 10, 1024);
        assert!(!result.truncated);
        assert_eq!(result.content, "");
        assert_eq!(result.total_lines, 1);
    }

    #[test]
    fn the_byte_cap_is_never_exceeded_except_by_one_oversized_line() {
        let text: String = (0..200)
            .map(|line| format!("line {line} ........................................\n"))
            .collect();
        for cap in [16usize, 64, 100, 1_000, 4_096] {
            let head = truncate_head(&text, 10_000, cap);
            assert!(
                head.content.len() <= cap,
                "head used {} bytes for a {cap} cap",
                head.content.len()
            );
            let tail = truncate_tail(&text, 10_000, cap);
            assert!(
                tail.content.len() <= cap || tail.first_line_exceeds_limit,
                "tail used {} bytes for a {cap} cap",
                tail.content.len()
            );
        }
    }

    #[test]
    fn head_is_a_prefix_and_tail_is_a_suffix_of_the_input() {
        let text = "alpha\nbeta\ngamma\ndelta";
        let head = truncate_head(text, 2, 1_024);
        assert!(text.starts_with(&head.content), "{}", head.content);
        let tail = truncate_tail(text, 2, 1_024);
        assert!(text.ends_with(&tail.content), "{}", tail.content);
        // The reported counts describe the text that was kept, not the input.
        assert_eq!(head.output_lines, head.content.split('\n').count());
        assert_eq!(tail.output_lines, tail.content.split('\n').count());
        assert_eq!(head.total_lines, 4);
    }

    #[test]
    fn wide_characters_are_never_cut_in_half() {
        let text = "第一行内容\n第二行内容\n第三行内容";
        let result = truncate_head(text, 10, text.len());
        assert!(
            !result.truncated,
            "the whole text fits under its own byte size"
        );
        // A tighter cap keeps whole lines: the content still round-trips as UTF-8.
        let tight = truncate_head(text, 10, "第一行内容".len());
        assert_eq!(tight.content, "第一行内容");
        assert_eq!(tight.truncated_by, Some(TruncatedBy::Bytes));
    }
}
