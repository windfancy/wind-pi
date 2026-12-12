//! System prompt construction.

use std::path::{Path, PathBuf};

use wind_pi_base::types::ToolSpec;
use wind_pi_kern::ports::context::Section;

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
        "edit" => {
            &["Use edit for targeted changes; every edits[].oldText must match a unique region."]
        }
        "bash" => &["Use bash for commands that file tools do not cover."],
        "grep" => &["Use grep to search file contents instead of bash rg or grep."],
        "find" => &["Use find to locate files instead of bash find."],
        "ls" => &["Use ls to list directories instead of bash ls."],
        _ => &[],
    }
}

/// Builds the system prompt: preamble, tools, rules, working directory, project context.
pub fn build_system_prompt(
    cwd: &Path,
    tools: &[ToolSpec],
    context_files: &[(PathBuf, String)],
) -> String {
    let mut sections = vec![
        "You are a coding assistant running inside wind-pi, a minimal coding agent harness. \
         Help users inspect files, run commands, and modify code."
            .to_string(),
    ];

    let tool_lines: Vec<String> = tools
        .iter()
        .map(|tool| {
            if let Some(brief) = tool
                .brief
                .as_deref()
                .filter(|brief| !brief.trim().is_empty())
            {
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

/// Appends the extra system-prompt sections: tools, skills, memory.
///
/// Separate from `build_system_prompt` because the sections come from loaded
/// resources and tools, which the builder does not see, and because a custom
/// `--system-prompt` still gets them. The sources live in [`crate::context`].
///
/// `budget` caps the tokens the sections may add (0 = unlimited): when the
/// total does not fit, reserved sections are placed first, then the rest by
/// descending priority, and the ones that do not fit are dropped whole. A
/// section whose opening tag is already in the prompt is skipped: a session
/// resumed from disk carries the system prompt it was created with, sections
/// included, and appending again would put two copies in front of the model
/// (two `<memory>` blocks with different facts).
///
/// A later section with the same tag replaces an earlier one, so a plugin can
/// take over `<skills>`. Accepted sections are written in priority order.
pub fn append_sections(
    prompt: &mut String,
    sections: impl IntoIterator<Item = Section>,
    budget: usize,
) {
    let mut kept: Vec<Section> = Vec::new();
    for section in sections {
        if section.content.trim().is_empty() {
            continue;
        }
        if prompt.contains(section_tag(&section.content)) {
            continue;
        }
        match kept.iter_mut().find(|existing| existing.tag == section.tag) {
            Some(existing) => *existing = section,
            None => kept.push(section),
        }
    }

    let mut order: Vec<usize> = (0..kept.len()).collect();
    order.sort_by(|a, b| kept[*b].priority.cmp(&kept[*a].priority).then(a.cmp(b)));
    let mut used = 0usize;
    let mut accepted = Vec::with_capacity(kept.len());
    // Two passes over the same priority order: the reserved sections first, so
    // the skill list cannot eat the room the memory section needs. A reserved
    // section is still dropped when it does not fit by itself — reserving is a
    // place in the queue, not a promise.
    for reserved in [true, false] {
        for index in &order {
            if kept[*index].reserved != reserved || accepted.contains(index) {
                continue;
            }
            let cost = wind_pi_base::tokens::estimate(&kept[*index].content);
            if budget > 0 && used + cost > budget {
                continue;
            }
            used += cost;
            accepted.push(*index);
        }
    }
    accepted.sort_unstable_by_key(|index| std::cmp::Reverse(kept[*index].priority));
    for index in accepted {
        prompt.push_str("\n\n");
        prompt.push_str(&kept[index].content);
    }
}

/// The tokens the system-prompt sections may take: an eighth of the context
/// window. 0 (pruning disabled) means unlimited, matching `--context-tokens 0`.
///
/// Measured in tokens, not characters: a CJK section costs one token per
/// character, so the old four-characters-per-token rule let it take four times
/// the room it was allowed.
pub fn section_budget(context_tokens: usize) -> usize {
    if context_tokens == 0 {
        0
    } else {
        context_tokens / 8
    }
}

/// The opening tag of a rendered section (`<skills>`, `<memory>`, ...).
fn section_tag(section: &str) -> &str {
    let trimmed = section.trim_start();
    match trimmed.find('>') {
        Some(end) if trimmed.starts_with('<') => &trimmed[..=end],
        _ => trimmed,
    }
}

/// Loads the nearest project instruction file, walking from `cwd` to the root.
pub fn load_context_files(cwd: &Path) -> Vec<(PathBuf, String)> {
    const NAMES: [&str; 3] = ["AGENTS.override.md", "AGENTS.md", "CLAUDE.md"];
    let mut current = Some(cwd);
    while let Some(dir) = current {
        for name in NAMES {
            let path = dir.join(name);
            if let Ok(content) = std::fs::read_to_string(&path)
                && !content.trim().is_empty()
            {
                return vec![(path, content)];
            }
        }
        current = dir.parent();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    fn feat_test_dir(name: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("test-tmp")
            .join(format!("feat-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create test directory");
        dir
    }

    use super::*;

    fn section(id: &str, tag: &str, priority: u8, content: &str) -> Section {
        Section {
            id: id.to_string(),
            tag: Some(tag.to_string()),
            priority,
            content: content.to_string(),
            reserved: false,
        }
    }

    fn reserved(id: &str, tag: &str, priority: u8, content: &str) -> Section {
        Section {
            reserved: true,
            ..section(id, tag, priority, content)
        }
    }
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
        let prompt =
            build_system_prompt(Path::new("/work/dir"), &[spec("read"), spec("bash")], &[]);
        assert!(prompt.contains("- read: Read file contents"));
        assert!(prompt.contains("- bash: Execute shell commands"));
        assert!(prompt.contains("Use read to examine files"));
        assert!(prompt.contains("<cwd>\n/work/dir\n</cwd>"));
        assert!(!prompt.contains("<project_context>"));
    }

    #[test]
    fn renders_project_instructions() {
        let files = vec![(
            PathBuf::from("/work/dir/AGENTS.md"),
            "# Rules\nBe direct.".to_string(),
        )];
        let prompt = build_system_prompt(Path::new("/work/dir"), &[spec("read")], &files);
        assert!(prompt.contains("<project_instructions path=\"/work/dir/AGENTS.md\">"));
        assert!(prompt.contains("Be direct."));
    }

    #[test]
    fn extra_sections_skip_empty_ones() {
        let mut prompt = String::from("base");
        append_sections(
            &mut prompt,
            [
                section("skills", "skills", 30, "<skills>\ns</skills>"),
                section("tools", "tools", 40, ""),
                section("memory", "memory", 20, "<memory>\nm</memory>"),
            ],
            0,
        );
        assert_eq!(
            prompt,
            "base\n\n<skills>\ns</skills>\n\n<memory>\nm</memory>"
        );

        let mut unchanged = String::from("base");
        append_sections(
            &mut unchanged,
            [
                section("tools", "tools", 40, ""),
                section("memory", "memory", 20, ""),
            ],
            0,
        );
        assert_eq!(unchanged, "base");
    }

    #[test]
    fn the_budget_drops_the_lowest_priority_section_whole() {
        let mut prompt = String::from("base");
        let tools = format!("<tools>\n{}\n</tools>", "t".repeat(200));
        let memory = format!("<memory>\n{}\n</memory>", "m".repeat(200));
        append_sections(
            &mut prompt,
            [
                section("tools", "tools", 40, &tools),
                section("memory", "memory", 20, &memory),
            ],
            wind_pi_base::tokens::estimate(&tools) + 5,
        );
        assert!(prompt.contains(&tools), "tools are kept first");
        assert!(!prompt.contains("<memory>"), "memory did not fit");
    }

    #[test]
    fn a_reserved_section_is_allocated_before_the_optional_ones() {
        let mut prompt = String::from("base");
        // A skill list big enough to eat the whole budget, and a memory section
        // that must survive it: the skill list is recallable, the memory is not.
        let skills = format!("<skills>\n{}\n</skills>", "s".repeat(400));
        let memory = format!("<memory>\n{}\n</memory>", "m".repeat(40));
        append_sections(
            &mut prompt,
            [
                section("skills", "skills", 30, &skills),
                reserved("memory", "memory", 20, &memory),
            ],
            wind_pi_base::tokens::estimate(&memory) + 20,
        );
        assert!(
            prompt.contains("<memory>"),
            "the reserved section was dropped"
        );
        assert!(
            !prompt.contains("<skills>"),
            "the optional section took the room"
        );
        // Placement still follows priority: memory last.
        assert!(prompt.starts_with("base\n\n<memory>"));
    }

    #[test]
    fn a_zero_budget_keeps_everything() {
        let mut prompt = String::from("base");
        let memory = format!("<memory>\n{}\n</memory>", "m".repeat(5000));
        append_sections(&mut prompt, [section("memory", "memory", 20, &memory)], 0);
        assert!(prompt.contains(&memory));
    }

    #[test]
    fn a_later_section_with_the_same_tag_replaces_the_earlier_one() {
        let mut prompt = String::from("base");
        append_sections(
            &mut prompt,
            [
                section("builtin", "skills", 30, "<skills>\nold</skills>"),
                section("plugin", "skills", 30, "<skills>\nnew</skills>"),
            ],
            0,
        );
        assert!(prompt.contains("new"));
        assert!(!prompt.contains("old"));
    }

    #[test]
    fn section_budget_is_an_eighth_of_the_window_in_tokens() {
        assert_eq!(section_budget(0), 0);
        assert_eq!(section_budget(128_000), 128_000 / 8);
    }

    #[test]
    fn a_section_already_in_the_prompt_is_not_added_twice() {
        // A resumed session carries the prompt it was created with, sections
        // included; appending must not leave two `<memory>` blocks.
        let mut prompt = String::from("base\n\n<memory>\nold fact\n</memory>");
        append_sections(
            &mut prompt,
            [section(
                "memory",
                "memory",
                20,
                "<memory>\nnew fact\n</memory>",
            )],
            0,
        );
        assert_eq!(prompt, "base\n\n<memory>\nold fact\n</memory>");
        assert!(!prompt.contains("new fact"));
    }

    #[test]
    fn finds_the_nearest_agents_file() {
        let root = feat_test_dir("prompt");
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
