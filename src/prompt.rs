//! System prompt construction, using pi's section layout.

use std::path::{Path, PathBuf};

use crate::ai::types::ToolSpec;

/// One-line tool descriptions shown to the model.
fn tool_snippet(name: &str) -> Option<&'static str> {
    match name {
        "read" => Some("Read file contents"),
        "write" => Some("Create or overwrite files"),
        "edit" => Some("Make precise file edits with exact text replacement"),
        "bash" => Some("Execute shell commands"),
        "ls" => Some("List directory contents"),
        "find" => Some("Find files by glob pattern"),
        "grep" => Some("Search file contents with regex"),
        _ => None,
    }
}

/// Rules a tool contributes to the default prompt.
fn tool_guidelines(name: &str) -> &'static [&'static str] {
    match name {
        "read" => &["Use read to examine files instead of cat or sed."],
        "write" => &["Use write only for new files or complete rewrites."],
        "edit" => &["Use edit for targeted changes; every edits[].oldText must match a unique region."],
        "bash" => &["Use bash for commands that file tools do not cover."],
        "grep" => &["Use grep to search file contents instead of bash rg or grep."],
        "find" => &["Use find to locate files instead of bash find."],
        "ls" => &["Use ls to list directories instead of bash ls."],
        _ => &[],
    }
}

/// Builds the system prompt: preamble, tools, rules, working directory, project context.
pub fn build_system_prompt(cwd: &Path, tools: &[ToolSpec], context_files: &[(PathBuf, String)]) -> String {
    let mut sections = vec![
        "You are a coding assistant running inside wind-pi, a minimal coding agent harness. \
         Help users inspect files, run commands, and modify code."
            .to_string(),
    ];

    let tool_lines: Vec<String> = tools
        .iter()
        .map(|tool| {
            if let Some(brief) = tool.brief.as_deref().filter(|brief| !brief.trim().is_empty()) {
                return format!("- {}: {brief}", tool.name);
            }
            match tool_snippet(&tool.name) {
                Some(snippet) => format!("- {}: {snippet}", tool.name),
                None => format!("- {}: {}", tool.name, tool.description),
            }
        })
        .collect();
    let tools_text = if tool_lines.is_empty() {
        "(none)".to_string()
    } else {
        tool_lines.join("\n")
    };
    sections.push(format!("<tools>\n{tools_text}\n</tools>"));

    let mut rules: Vec<&str> = Vec::new();
    for tool in tools {
        for rule in tool_guidelines(&tool.name) {
            if !rules.contains(rule) {
                rules.push(rule);
            }
        }
    }
    rules.push("Be concise in your responses");
    rules.push("Show file paths clearly when working with files");
    let rules_text = rules
        .iter()
        .map(|rule| format!("- {rule}"))
        .collect::<Vec<_>>()
        .join("\n");
    sections.push(format!("<rules>\n{rules_text}\n</rules>"));
    sections.push(format!("<cwd>\n{}\n</cwd>", cwd.display()));

    if !context_files.is_empty() {
        let mut context = String::from("<project_context>\n");
        for (path, content) in context_files {
            context.push_str(&format!(
                "<project_instructions path=\"{}\">\n{}\n</project_instructions>\n",
                path.display(),
                content.trim_end()
            ));
        }
        context.push_str("</project_context>");
        sections.push(context);
    }

    sections.join("\n\n")
}

/// Loads the nearest project instruction file, walking from `cwd` to the root.
pub fn load_context_files(cwd: &Path) -> Vec<(PathBuf, String)> {
    const NAMES: [&str; 3] = ["AGENTS.override.md", "AGENTS.md", "CLAUDE.md"];
    let mut current = Some(cwd);
    while let Some(dir) = current {
        for name in NAMES {
            let path = dir.join(name);
            if let Ok(content) = std::fs::read_to_string(&path)
                && !content.trim().is_empty() {
                    return vec![(path, content)];
                }
        }
        current = dir.parent();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_string(),
            brief: None,
            description: "does things".to_string(),
            parameters: json!({ "type": "object" }),
        }
    }

    #[test]
    fn includes_tools_rules_and_cwd() {
        let prompt = build_system_prompt(Path::new("/work/dir"), &[spec("read"), spec("bash")], &[]);
        assert!(prompt.contains("- read: Read file contents"));
        assert!(prompt.contains("- bash: Execute shell commands"));
        assert!(prompt.contains("Use read to examine files"));
        assert!(prompt.contains("<cwd>\n/work/dir\n</cwd>"));
        assert!(!prompt.contains("<project_context>"));
    }

    #[test]
    fn renders_project_instructions() {
        let files = vec![(PathBuf::from("/work/dir/AGENTS.md"), "# Rules\nBe direct.".to_string())];
        let prompt = build_system_prompt(Path::new("/work/dir"), &[spec("read")], &files);
        assert!(prompt.contains("<project_instructions path=\"/work/dir/AGENTS.md\">"));
        assert!(prompt.contains("Be direct."));
    }

    #[test]
    fn finds_the_nearest_agents_file() {
        let root = crate::test_support::temp_dir("prompt");
        let nested = root.join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(root.join("AGENTS.md"), "root rules").unwrap();
        std::fs::write(nested.join("AGENTS.md"), "nested rules").unwrap();

        let files = load_context_files(&nested);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].1, "nested rules");
        let _ = std::fs::remove_dir_all(&root);
    }
}
