//! Context compaction: summarize older turns and keep the recent ones.

use std::sync::Mutex;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::ai::ChatRequest;
use crate::ai::Provider;
use crate::ai::event::AssistantEvent;
use crate::ai::types::{Message, Model, now_millis};
use crate::session::SessionManager;

pub const DEFAULT_RESERVE_TOKENS: u64 = 16_384;
pub const DEFAULT_KEEP_RECENT_TOKENS: u64 = 20_000;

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

/// Rough token estimate: a token per four characters plus per-message overhead.
pub fn estimate_tokens(messages: &[Message]) -> usize {
    let characters: usize = messages.iter().map(estimate_message_tokens).sum::<u64>() as usize;
    characters / 4 + messages.len() * 4
}

/// Rough token estimate for one message, in characters.
pub fn estimate_message_tokens(message: &Message) -> u64 {
    match message {
        Message::System { content, .. } => content.chars().count() as u64,
        Message::User { content, .. } => content.chars().count() as u64,
        Message::Assistant(assistant) => assistant
            .content
            .iter()
            .map(|content| match content {
                crate::ai::types::Content::Text(text)
                | crate::ai::types::Content::Thinking(text) => text.chars().count() as u64,
                crate::ai::types::Content::ToolCall(call) => {
                    call.name.chars().count() as u64
                        + call.arguments.to_string().chars().count() as u64
                }
            })
            .sum(),
        Message::ToolResult {
            content, tool_name, ..
        } => (content.chars().count() + tool_name.chars().count()) as u64,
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
    let threshold = context_window.saturating_sub(settings.reserve_tokens as usize);
    estimated_tokens > threshold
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
        content: format!("Summary of earlier conversation:\n{summary}"),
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
    start
}

/// Asks the model for a structured summary of the transcript.
pub(crate) async fn summarize<P: Provider>(
    provider: &P,
    model: &Model,
    messages: &[Message],
) -> Result<String> {
    let transcript = render_transcript(messages);
    let prompt = format!(
        "Summarize the conversation below so another model can continue the work.\n\n\
         Include the user's goals and constraints, what was done (files read or changed, commands run), \
         key decisions, the current state, and the exact next steps. Note any errors or pending work. \
         Be concise but complete. Do not invent facts.\n\n\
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
    Ok(text)
}

fn render_transcript(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        let (role, text) = match message {
            Message::System { .. } => continue,
            Message::User { content, .. } => ("user", content.clone()),
            Message::Assistant(assistant) => {
                let mut text = assistant.text();
                for call in assistant.tool_calls() {
                    text.push_str(&format!(
                        "\n[tool call {} {}]",
                        call.name, call.arguments
                    ));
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
    fn keeps_recent_messages_by_token_budget() {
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
        assert_eq!(keep_recent_start(&messages, 4_500), 1);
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
