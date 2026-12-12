//! Context compaction: summarize older turns and keep the recent ones.

use std::sync::Mutex;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::event::AssistantEvent;
use crate::provider::ChatRequest;
use crate::provider::Provider;
use crate::session::SessionManager;
use crate::types::{Message, Model, now_millis};

pub const DEFAULT_RESERVE_TOKENS: u64 = 16_384;
pub const DEFAULT_KEEP_RECENT_TOKENS: u64 = 20_000;

/// Share of the context window at which old turns are summarized.
///
/// The same percentage turns the footer gauge red, so "the number is high" and
/// "compaction runs" always agree. A window-sized reserve alone would delay the
/// summary until the window is all but full: 1M tokens minus the default 16k
/// reserve only trips at 98%.
pub const COMPACT_AT_PERCENT: usize = 80;

/// Compaction settings, nested under `compaction` in settings files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactionSettings {
    pub enabled: bool,
    pub reserve_tokens: u64,
    pub keep_recent_tokens: u64,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_tokens: DEFAULT_RESERVE_TOKENS,
            keep_recent_tokens: DEFAULT_KEEP_RECENT_TOKENS,
        }
    }
}

/// What one compaction did.
#[derive(Debug, Clone, Copy)]
pub struct CompactionOutcome {
    pub messages_before: usize,
    pub messages_after: usize,
    pub tokens_before: usize,
}

/// Token weight of one message, in quarter-tokens.
///
/// ASCII text averages about four characters per token, but CJK and other
/// non-ASCII scripts average closer to one token per character. Counting every
/// character as a quarter token made a Chinese transcript look four times
/// smaller than the provider reported, so compaction never fired while the
/// footer already showed 84%.
fn message_units(message: &Message) -> u64 {
    fn units(text: &str) -> u64 {
        text.chars().map(|c| if c.is_ascii() { 1 } else { 4 }).sum()
    }
    match message {
        Message::System { content, .. } => units(content),
        Message::User { content, .. } => units(content),
        Message::Assistant(assistant) => assistant
            .content
            .iter()
            .map(|content| match content {
                crate::types::Content::Text(text) | crate::types::Content::Thinking(text) => {
                    units(text)
                }
                crate::types::Content::ToolCall(call) => {
                    units(&call.name) + units(&call.arguments.to_string())
                }
            })
            .sum(),
        Message::ToolResult {
            content, tool_name, ..
        } => units(content) + units(tool_name),
    }
}

/// Rough token estimate: quarter-tokens plus per-message overhead.
pub fn estimate_tokens(messages: &[Message]) -> usize {
    let units: u64 = messages.iter().map(message_units).sum();
    (units / 4) as usize + messages.len() * 4
}

/// Rough token estimate for one message.
pub fn estimate_message_tokens(message: &Message) -> u64 {
    message_units(message).div_ceil(4)
}

/// Token count at which the transcript is compacted.
///
/// Whichever comes first: `COMPACT_AT_PERCENT` of the window, or the window
/// minus the configured reserve. The cap matters for small windows, where a
/// fixed 16k reserve would otherwise leave no threshold at all and compact on
/// every single message.
pub fn compact_threshold(settings: &CompactionSettings, context_window: usize) -> usize {
    let share = context_window / 100 * COMPACT_AT_PERCENT;
    let headroom = context_window.saturating_sub(settings.reserve_tokens as usize);
    // A reserve wider than the window itself leaves no headroom to shorten;
    // keep the share so a small window still has a threshold above zero.
    if headroom == 0 {
        share
    } else {
        share.min(headroom)
    }
}

/// Whether the request transcript has passed the compaction threshold.
pub fn should_compact(
    settings: &CompactionSettings,
    estimated_tokens: usize,
    context_window: usize,
) -> bool {
    if !settings.enabled || context_window == 0 {
        return false;
    }
    estimated_tokens > compact_threshold(settings, context_window)
}

/// Summarizes and replaces older messages when the window is nearly full.
pub async fn maybe_compact<P: Provider>(
    provider: &P,
    model: &Model,
    messages: &mut Vec<Message>,
    session: Option<&Mutex<SessionManager>>,
    settings: &CompactionSettings,
    context_window: usize,
) -> Result<Option<CompactionOutcome>> {
    let tokens_before = estimate_tokens(messages);
    if !should_compact(settings, tokens_before, context_window) {
        return Ok(None);
    }
    let summary = summarize(provider, model, messages).await?;
    let outcome = apply_summary(messages, session, &summary, settings, tokens_before)?;
    Ok(Some(outcome))
}

/// Runs a summary request, then rewrites the transcript to summary + recent.
pub async fn compact_now<P: Provider>(
    provider: &P,
    model: &Model,
    messages: &mut Vec<Message>,
    session: Option<&Mutex<SessionManager>>,
    settings: &CompactionSettings,
) -> Result<CompactionOutcome> {
    let tokens_before = estimate_tokens(messages);
    if messages.is_empty() {
        bail!("nothing to compact");
    }
    let summary = summarize(provider, model, messages).await?;
    apply_summary(messages, session, &summary, settings, tokens_before)
}

fn apply_summary(
    messages: &mut Vec<Message>,
    session: Option<&Mutex<SessionManager>>,
    summary: &str,
    settings: &CompactionSettings,
    tokens_before: usize,
) -> Result<CompactionOutcome> {
    let before = messages.len();
    let summary_message = Message::User {
        content: format!("{SUMMARY_PREFIX}\n{summary}"),
        images: Vec::new(),
        timestamp: now_millis(),
    };

    let rebuilt = match session {
        Some(session) => {
            let mut guard = session
                .lock()
                .map_err(|_| anyhow::anyhow!("the session lock is poisoned"))?;
            guard.apply_compaction(summary, settings.keep_recent_tokens, tokens_before)?
        }
        None => {
            let keep_from = keep_recent_start(messages, settings.keep_recent_tokens);
            let mut rebuilt = vec![summary_message.clone()];
            rebuilt.extend_from_slice(&messages[keep_from..]);
            rebuilt
        }
    };
    *messages = rebuilt;
    Ok(CompactionOutcome {
        messages_before: before,
        messages_after: messages.len(),
        tokens_before,
    })
}

/// Index of the first message kept after a compaction.
///
/// The token count is only half the answer: the cut has to land somewhere the
/// transcript stays valid, see [`align_cut`].
fn keep_recent_start(messages: &[Message], keep_recent_tokens: u64) -> usize {
    let mut tokens = 0u64;
    let mut start = messages.len().saturating_sub(1);
    for (index, message) in messages.iter().enumerate().rev() {
        tokens += estimate_message_tokens(message);
        start = index;
        if tokens >= keep_recent_tokens {
            break;
        }
    }
    let refs: Vec<&Message> = messages.iter().collect();
    align_cut(&refs, start)
}

/// Moves `start` back to the first message a kept window may begin with.
///
/// Two rules, both about the wire format rather than about size:
///
/// * a `tool_result` may never lead: every provider rejects a result whose
///   `tool_call` was summarized away;
/// * an `assistant` message is kept together with the user turn that prompted
///   it, so the model does not answer a question that is no longer in context.
///
/// Both rules can push the kept window past its token budget. Correctness wins:
/// an oversized transcript still works, an orphaned tool result does not.
pub fn align_cut(messages: &[&Message], start: usize) -> usize {
    if messages.is_empty() {
        return 0;
    }
    let mut index = start.min(messages.len() - 1);
    // A run of tool results belongs to the assistant message just above it.
    while index > 0 && matches!(messages[index], Message::ToolResult { .. }) {
        index -= 1;
    }
    // Walk back to the user turn that opened this exchange.
    if matches!(messages[index], Message::Assistant(_)) {
        while index > 0 && !matches!(messages[index], Message::User { .. }) {
            index -= 1;
        }
    }
    // A system message is re-rendered from settings, never replayed.
    while index + 1 < messages.len() && matches!(messages[index], Message::System { .. }) {
        index += 1;
    }
    index
}

/// Files the transcript read and changed, in first-seen order.
///
/// Extracted in code rather than left to the summarizer: `render_transcript`
/// truncates long tool calls, so a model-written file list would quietly lose
/// entries exactly when the transcript is at its largest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TouchedFiles {
    pub read: Vec<String>,
    pub modified: Vec<String>,
}

impl TouchedFiles {
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.modified.is_empty()
    }

    /// Adds `other` without duplicating entries that are already known.
    ///
    /// Order is preserved so the summary reads the same way twice — a summary
    /// that reorders itself would invalidate the prompt cache for no reason.
    fn extend(&mut self, other: &TouchedFiles) {
        push_unique(&mut self.read, &other.read);
        push_unique(&mut self.modified, &other.modified);
    }
}

fn push_unique(target: &mut Vec<String>, source: &[String]) {
    for item in source {
        if !target.iter().any(|existing| existing == item) {
            target.push(item.clone());
        }
    }
}

/// Collects the file paths a transcript's `read` / `write` / `edit` calls used.
pub fn touched_files(messages: &[Message]) -> TouchedFiles {
    let mut files = TouchedFiles::default();
    for message in messages {
        let Message::Assistant(assistant) = message else {
            continue;
        };
        for call in assistant.tool_calls() {
            let Some(path) = call.arguments.get("path").and_then(|value| value.as_str()) else {
                continue;
            };
            match call.name.as_str() {
                "read" => push_unique(&mut files.read, &[path.to_string()]),
                "write" | "edit" => push_unique(&mut files.modified, &[path.to_string()]),
                _ => {}
            }
        }
    }
    files
}

/// Reads the file list a previous compaction recorded into its summary.
///
/// Compaction rewrites the transcript, so the tool calls that touched a file
/// may already be gone. The summary carries the list forward in a fixed format,
/// which makes the accumulation survive an arbitrary number of compactions
/// without adding a field to the session format.
pub fn carried_files(messages: &[Message]) -> TouchedFiles {
    let mut files = TouchedFiles::default();
    for message in messages {
        let Message::User { content, .. } = message else {
            continue;
        };
        if !content.starts_with(SUMMARY_PREFIX) {
            continue;
        }
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix(FILES_READ_PREFIX) {
                push_unique(&mut files.read, &split_paths(rest));
            } else if let Some(rest) = line.strip_prefix(FILES_MODIFIED_PREFIX) {
                push_unique(&mut files.modified, &split_paths(rest));
            }
        }
    }
    files
}

fn split_paths(value: &str) -> Vec<String> {
    value
        .split(FILE_SEPARATOR)
        .map(str::trim)
        .filter(|item| !item.is_empty() && *item != FILES_NONE)
        .map(str::to_owned)
        .collect()
}

/// Appends the file list to a summary in the format [`carried_files`] reads.
fn append_files(summary: &str, files: &TouchedFiles) -> String {
    if files.is_empty() {
        return summary.to_string();
    }
    let mut out = summary.trim_end().to_string();
    out.push_str("\n\n");
    out.push_str(FILES_READ_PREFIX);
    out.push_str(&join_paths(&files.read));
    out.push('\n');
    out.push_str(FILES_MODIFIED_PREFIX);
    out.push_str(&join_paths(&files.modified));
    out
}

fn join_paths(paths: &[String]) -> String {
    if paths.is_empty() {
        FILES_NONE.to_string()
    } else {
        paths.join(FILE_SEPARATOR)
    }
}

/// Prefix of a compaction summary message in the transcript.
use crate::session::format::SUMMARY_PREFIX;
const FILES_READ_PREFIX: &str = "Files read: ";
const FILES_MODIFIED_PREFIX: &str = "Files modified: ";
const FILES_NONE: &str = "none";
const FILE_SEPARATOR: &str = ", ";

/// Asks the model for a structured summary of the transcript.
///
/// The file list is appended afterwards, so it survives even if the model
/// ignores the instruction to mention which files the work touched.
pub async fn summarize<P: Provider>(
    provider: &P,
    model: &Model,
    messages: &[Message],
) -> Result<String> {
    let files = summary_files(messages);
    let transcript = render_transcript(messages);
    let file_note = if files.is_empty() {
        String::new()
    } else {
        format!(
            "\nFiles already read: {}\nFiles already modified: {}\n",
            join_paths(&files.read),
            join_paths(&files.modified)
        )
    };
    let prompt = format!(
        "Summarize the conversation below so another model can continue the work.\n\n\
         Include the user's goals and constraints, what was done (files read or changed, commands run), \
         key decisions, the current state, and the exact next steps. Note any errors or pending work. \
         Be concise but complete. Do not invent facts.\n{file_note}\n\
         <transcript>\n{transcript}\n</transcript>"
    );
    let request_messages = vec![Message::User {
        content: prompt,
        images: Vec::new(),
        timestamp: now_millis(),
    }];
    let tools = Vec::new();
    let request = ChatRequest {
        system_prompt: "You summarize coding conversations for context compaction. Reply with the summary only.",
        messages: &request_messages,
        tools: &tools,
    };
    let mut events = provider.stream(model, request).await?;
    let mut text = String::new();
    while let Some(event) = events.recv().await {
        match event {
            AssistantEvent::TextDelta { delta } => text.push_str(&delta),
            AssistantEvent::Error { message } => bail!("{message}"),
            AssistantEvent::Done { .. } => break,
            _ => {}
        }
    }
    if text.trim().is_empty() {
        bail!("the summarizer returned no text");
    }
    Ok(append_files(&text, &files))
}

/// File list for a summary: what the kept transcript touched plus whatever an
/// earlier compaction already recorded.
fn summary_files(messages: &[Message]) -> TouchedFiles {
    let mut files = carried_files(messages);
    files.extend(&touched_files(messages));
    files
}

/// Renders the transcript as plain text, for a summary or a memory extraction.
pub fn render_transcript(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        let (role, text) = match message {
            Message::System { .. } => continue,
            Message::User { content, .. } => ("user", content.clone()),
            Message::Assistant(assistant) => {
                let mut text = assistant.text();
                for call in assistant.tool_calls() {
                    text.push_str(&format!("\n[tool call {} {}]", call.name, call.arguments));
                }
                ("assistant", text)
            }
            Message::ToolResult {
                tool_name,
                content,
                is_error,
                ..
            } => (
                "tool",
                format!(
                    "{}({}) {}",
                    if *is_error { "error " } else { "" },
                    tool_name,
                    content
                ),
            ),
        };
        out.push_str(role);
        out.push_str(": ");
        out.push_str(&truncate_chars(&text, 4_000));
        out.push_str("\n\n");
    }
    if out.chars().count() > 200_000 {
        let tail: String = out.chars().skip(out.chars().count() - 200_000).collect();
        return format!("[earlier transcript omitted]\n{tail}");
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let truncated: String = text.chars().take(max_chars).collect();
    format!("{truncated}...")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AssistantMessage, Content, StopReason, ToolCall, Usage};

    fn user(text: &str) -> Message {
        Message::User {
            content: text.to_string(),
            images: Vec::new(),
            timestamp: 0,
        }
    }

    fn assistant(text: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::Text(text.to_string())],
            provider: "test".to_string(),
            model: "test".to_string(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 0,
        })
    }

    fn assistant_calling(name: &str, path: &str) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall(ToolCall {
                id: "call-1".to_string(),
                name: name.to_string(),
                arguments: serde_json::json!({ "path": path }),
                arguments_error: None,
            })],
            provider: "test".to_string(),
            model: "test".to_string(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 0,
        })
    }

    fn tool_result(id: &str) -> Message {
        Message::ToolResult {
            tool_call_id: id.to_string(),
            tool_name: "read".to_string(),
            content: "contents".to_string(),
            images: Vec::new(),
            is_error: false,
            timestamp: 0,
        }
    }

    #[test]
    fn a_cut_never_starts_on_a_tool_result() {
        let messages = [
            user("read it"),
            assistant_calling("read", "a.rs"),
            tool_result("call-1"),
        ];
        let refs: Vec<&Message> = messages.iter().collect();
        // Budget said "start at the tool result"; the format says the whole
        // exchange has to stay together.
        assert_eq!(align_cut(&refs, 2), 0);
    }

    #[test]
    fn a_cut_keeps_the_user_turn_with_its_answer() {
        let messages = [
            user("first"),
            assistant("a1"),
            user("second"),
            assistant("a2"),
        ];
        let refs: Vec<&Message> = messages.iter().collect();
        assert_eq!(align_cut(&refs, 3), 2);
        assert_eq!(
            align_cut(&refs, 2),
            2,
            "a user message is already a legal start"
        );
        assert_eq!(align_cut(&refs, 0), 0);
    }

    #[test]
    fn keep_recent_start_returns_a_legal_cut() {
        let messages = [
            user("read it"),
            assistant_calling("read", "a.rs"),
            tool_result("call-1"),
        ];
        // A zero budget would otherwise keep only the final tool result.
        assert_eq!(keep_recent_start(&messages, 0), 0);
        // A user message is already a legal start.
        let tail = [
            user("read it"),
            assistant_calling("read", "a.rs"),
            tool_result("call-1"),
            user("thanks"),
        ];
        assert_eq!(keep_recent_start(&tail, 0), 3);
    }

    #[test]
    fn touched_files_separate_reading_from_changing() {
        let messages = [
            user("go"),
            assistant_calling("read", "src/a.rs"),
            tool_result("call-1"),
            assistant_calling("edit", "src/b.rs"),
            assistant_calling("write", "src/c.rs"),
            assistant_calling("bash", "/bin/sh"),
        ];
        let files = touched_files(&messages);
        assert_eq!(files.read, vec!["src/a.rs".to_string()]);
        assert_eq!(
            files.modified,
            vec!["src/b.rs".to_string(), "src/c.rs".to_string()]
        );
    }

    #[test]
    fn the_file_list_survives_a_second_compaction() {
        let files = TouchedFiles {
            read: vec!["src/a.rs".to_string()],
            modified: vec!["src/b.rs".to_string()],
        };
        let summary = append_files("did the work", &files);
        let carried = carried_files(&[user(&format!("{SUMMARY_PREFIX}\n{summary}"))]);
        assert_eq!(carried, files);
    }

    #[test]
    fn an_empty_file_list_is_not_written() {
        assert_eq!(append_files("plain", &TouchedFiles::default()), "plain");
    }

    #[test]
    fn carried_files_ignore_ordinary_user_messages() {
        let files = carried_files(&[user("Files read: src/a.rs")]);
        assert!(files.is_empty(), "only compaction summaries are parsed");
    }

    #[test]
    fn threshold_respects_reserve_and_enabled() {
        let settings = CompactionSettings {
            enabled: true,
            reserve_tokens: 1_000,
            keep_recent_tokens: 2_000,
        };
        assert!(!should_compact(&settings, 1_000, 10_000));
        assert!(should_compact(&settings, 9_001, 10_000));
        let disabled = CompactionSettings {
            enabled: false,
            ..settings
        };
        assert!(!should_compact(&disabled, 100_000, 10_000));
    }

    #[test]
    fn compacts_a_million_token_window_before_it_is_nearly_full() {
        let settings = CompactionSettings::default();
        let window = 1_024_000usize;
        // The footer shows real provider usage, so a gauge at 84% must already
        // have compacted: the old `window - reserve` rule waited for 98%.
        assert!(should_compact(&settings, window * 84 / 100, window));
        assert!(!should_compact(&settings, window * 79 / 100, window));
        assert_eq!(compact_threshold(&settings, window), window * 80 / 100);
    }

    #[test]
    fn a_large_reserve_compacts_even_earlier() {
        let settings = CompactionSettings {
            reserve_tokens: 40_000,
            ..CompactionSettings::default()
        };
        assert_eq!(compact_threshold(&settings, 100_000), 60_000);
    }

    #[test]
    fn small_windows_still_have_a_threshold() {
        // Reserve larger than the window used to saturate the threshold to 0,
        // which compacted on every message.
        let settings = CompactionSettings::default();
        assert_eq!(compact_threshold(&settings, 8_000), 6_400);
        assert!(!should_compact(&settings, 100, 8_000));
    }

    #[test]
    fn wide_scripts_count_as_roughly_one_token_per_character() {
        let ascii = Message::User {
            content: "a".repeat(4_000),
            images: Vec::new(),
            timestamp: 0,
        };
        let chinese = Message::User {
            content: "中".repeat(4_000),
            images: Vec::new(),
            timestamp: 0,
        };
        assert_eq!(estimate_message_tokens(&ascii), 1_000);
        assert_eq!(estimate_message_tokens(&chinese), 4_000);
    }

    #[test]
    fn keeps_recent_messages_by_token_budget() {
        // 4 000 ASCII characters are about 1 000 tokens each.
        let messages = vec![
            Message::User {
                content: "a".repeat(4_000),
                images: Vec::new(),
                timestamp: 0,
            },
            Message::User {
                content: "b".repeat(4_000),
                images: Vec::new(),
                timestamp: 0,
            },
            Message::User {
                content: "c".repeat(4_000),
                images: Vec::new(),
                timestamp: 0,
            },
        ];
        assert_eq!(keep_recent_start(&messages, 1_500), 1);
        assert_eq!(keep_recent_start(&messages, 0), 2);
        assert_eq!(keep_recent_start(&messages, 100_000), 0);
    }

    #[test]
    fn renders_roles_and_truncates() {
        let messages = vec![Message::User {
            content: "hello".to_string(),
            images: Vec::new(),
            timestamp: 0,
        }];
        let text = render_transcript(&messages);
        assert!(text.contains("user: hello"));
    }
}
