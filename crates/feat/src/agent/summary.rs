//! One-line summaries of tool calls for terminal output.

use serde_json::Value;

use wind_pi_base::types::ToolCall;

/// A short human-readable form of a tool call, e.g. `read src/main.rs`.
pub fn summarize_call(call: &ToolCall) -> String {
    let arguments = &call.arguments;
    let detail = match call.name.as_str() {
        "read" | "write" | "edit" => arguments
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string),
        "bash" | "powershell" => arguments
            .get("command")
            .and_then(Value::as_str)
            .map(|command| first_line(command, 100)),
        "find" | "grep" => arguments
            .get("pattern")
            .and_then(Value::as_str)
            .map(|pattern| first_line(pattern, 100)),
        "ls" => arguments
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string),
        "ask_question" => arguments
            .get("question")
            .and_then(Value::as_str)
            .map(|question| first_line(question, 100)),
        _ => None,
    };
    let detail = if call.name == "read" {
        detail.map(|path| read_range(&path, arguments))
    } else if call.name == "edit" {
        detail.map(|path| {
            let edits = arguments
                .get("edits")
                .and_then(Value::as_array)
                .map_or(1, Vec::len);
            format!("{path} x{edits}")
        })
    } else {
        detail
    };
    match detail {
        Some(detail) if !detail.is_empty() => format!("{} {}", call.name, detail),
        _ => call.name.clone(),
    }
}

/// `path` plus the requested line range, e.g. `src/main.rs:1-200`.
fn read_range(path: &str, arguments: &Value) -> String {
    let offset = arguments.get("offset").and_then(Value::as_u64);
    let limit = arguments.get("limit").and_then(Value::as_u64);
    match (offset, limit) {
        (None, None) => path.to_string(),
        (Some(start), None) => format!("{path}:{start}-"),
        (None, Some(count)) => format!("{path}:1-{count}"),
        (Some(start), Some(count)) => format!(
            "{path}:{start}-{}",
            start.saturating_add(count.saturating_sub(1))
        ),
    }
}

/// First line of a text, shortened to `max_chars`.
fn first_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let shortened: String = line.chars().take(max_chars).collect();
    format!("{shortened}...")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: "call_1".to_string(),
            name: name.to_string(),
            arguments,
            arguments_error: None,
        }
    }

    #[test]
    fn shows_file_paths_and_first_command_line() {
        assert_eq!(
            summarize_call(&call("read", json!({ "path": "src/main.rs" }))),
            "read src/main.rs"
        );
        assert_eq!(
            summarize_call(&call("bash", json!({ "command": "ls -la\necho done" }))),
            "bash ls -la"
        );
        // The shell tool exists on Windows too; it used to show only its name,
        // so the transcript said `powershell` and nothing about what ran.
        assert_eq!(
            summarize_call(&call(
                "powershell",
                json!({ "command": "Get-ChildItem C:\\tmp\nWrite-Output done" })
            )),
            "powershell Get-ChildItem C:\\tmp"
        );
    }

    #[test]
    fn falls_back_to_the_tool_name() {
        assert_eq!(summarize_call(&call("bash", json!({}))), "bash");
    }
}
