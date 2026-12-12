//! One evaluation of a task's context, producing writes for L1/L2/L3.
//!
//! The evaluator asks the model for a strict four-part JSON object. Anything
//! malformed degrades to an empty result with a `skip` note rather than a
//! partial write: a fact that could not be parsed is not a fact we can trust.

use anyhow::{Context, Result, bail};
use wind_pi_base::event::AssistantEvent;
use wind_pi_base::provider::{ChatRequest, Provider};
use wind_pi_base::types::{Message, Model, now_millis};

use super::{
    DailyMemory, DailySessionLine, Evaluation, EvalCursor, LongTermOp, Memory, MemoryEntry,
    MemoryKind, MemoryPaths, MemoryScope, SessionMemory, SkipItem, SourceRef, store,
};

/// What applying an evaluation actually did, for the UI notice.
#[derive(Debug, Default)]
pub struct ApplyOutcome {
    pub staged: usize,
    pub skipped: Vec<SkipItem>,
}

/// How the trigger decides when to evaluate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalMode {
    Off,
    /// Once when the agent run ends.
    Task,
    /// Every N turns inside a run.
    Turn,
}

impl EvalMode {
    pub fn parse(text: &str) -> Self {
        match text.to_ascii_lowercase().as_str() {
            "off" | "never" => Self::Off,
            "turn" | "turns" => Self::Turn,
            _ => Self::Task,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Task => "task",
            Self::Turn => "turn",
        }
    }
}

/// Whether an evaluation should run now.
///
/// `Task` fires at every task boundary (`is_end = true`). `Turn` fires only at
/// a boundary whose session turn count is a multiple of `every`, so the cost is
/// "one evaluation per N user turns" rather than one per task. `Off` never
/// fires.
///
/// The count is the number of user messages in the transcript, not a counter
/// kept by the evaluator: a counter advanced only *after* a successful write
/// could never reach the interval (the comparison used to be
/// `turn > last_turn && turn % every == 0` with `turn = last_turn + 1`, which
/// is true only when `every == 1`). Messages that a skipped window carried are
/// not lost — [`new_messages`] hands them to the next evaluation.
pub fn should_evaluate(mode: EvalMode, is_end: bool, user_turns: usize, every: usize) -> bool {
    match mode {
        EvalMode::Off => false,
        EvalMode::Task => is_end,
        EvalMode::Turn => {
            let every = every.max(1);
            is_end && user_turns > 0 && user_turns.is_multiple_of(every)
        }
    }
}

/// The part of the transcript this evaluation has not seen yet.
///
/// Two cases restart from the beginning: a different session (the cursor
/// belongs to another one), and a transcript shorter than the cursor's index —
/// compaction replaced the older turns, so the old index points past the end
/// and slicing it would hand the evaluator nothing.
pub fn new_messages<'a>(
    cursor: &EvalCursor,
    session_id: &str,
    messages: &'a [Message],
) -> &'a [Message] {
    if cursor.last_session_id != session_id || messages.len() < cursor.last_message_index {
        return messages;
    }
    messages
        .get(cursor.last_message_index..)
        .unwrap_or(&[])
}

/// How many user turns the session has had; the unit `EvalMode::Turn` counts.
pub fn count_user_turns(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|message| matches!(message, Message::User { .. }))
        .count()
}

/// Builds the evaluator prompt from incremental context and the existing layers.
/// Renders the evaluation prompt.
///
/// `budget` caps the transcript in tokens: a long session used to overflow the
/// request and fail the whole evaluation, so the head and tail are kept and the
/// middle (tool output) is dropped, exactly as the old extractor did.
pub fn build_prompt(
    messages: &[Message],
    session: Option<&SessionMemory>,
    daily: Option<&DailyMemory>,
    long_term_titles: &[String],
    max_candidates: usize,
    budget: usize,
) -> String {
    let transcript = super::window(
        &messages
            .iter()
            .map(render_message)
            .collect::<Vec<_>>()
            .join("\n"),
        budget,
    );
    let session_text = session
        .map(|summary| {
            format!(
                "- goal: {}\n- decisions: {}\n- open: {}",
                summary.goal,
                summary.decisions.join("; "),
                summary.open_questions.join("; ")
            )
        })
        .unwrap_or_else(|| "- none".to_string());
    let daily_text = daily
        .map(|day| {
            format!(
                "- highlights: {}\n- decisions: {}",
                day.highlights.join("; "),
                day.decisions.join("; ")
            )
        })
        .unwrap_or_else(|| "- none".to_string());
    let known = if long_term_titles.is_empty() {
        "- none".to_string()
    } else {
        long_term_titles
            .iter()
            .map(|title| format!("- {title}"))
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "Read this task's new context and decide what belongs in each memory layer.\n\n\
         Long-term facts must stay true in later sessions: work habits, project conventions, \
         environment quirks, decisions and their reasons. Do not store task state, conversation \
         events, secrets, tokens, or guesses the user never confirmed.\n\n\
         Session summary captures this session's goal, decisions, open questions, artifacts and \
         key turns. Daily summary captures today's highlights, decisions and carried-forward work.\n\n\
         Reply with ONE JSON object and nothing else:\n\
         {{\"long_term\":[{{\"op\":\"add|update|delete\", ...}}], \
         \"session\":{{\"goal\":\"...\",\"decisions\":[...],\"open_questions\":[...],\"artifacts\":[...],\"key_turns\":[{{\"turn\":0,\"note\":\"...\"}}],\"keywords\":[...]}}, \
         \"daily\":{{\"highlights\":[...],\"decisions\":[...],\"carried_forward\":[...]}}, \
         \"skip\":[{{\"what\":\"...\",\"reason\":\"...\"}}]}}\n\
         At most {max_candidates} long-term operations. Use [] / null when a layer has nothing.\n\
         Only use \"update\"/\"delete\" with an id from the known list below.\n\n\
         <known_long_term>\n{known}\n</known_long_term>\n\
         <session_so_far>\n{session_text}\n</session_so_far>\n\
         <today>\n{daily_text}\n</today>\n\
         <new_context>\n{transcript}\n</new_context>"
    )
}

fn render_message(message: &Message) -> String {
    match message {
        Message::User { content, .. } => format!("user: {content}"),
        Message::Assistant(assistant) => format!("assistant: {}", assistant.text()),
        Message::ToolResult {
            tool_name, content, ..
        } => format!("tool[{tool_name}]: {content}"),
        Message::System { content, .. } => format!("system: {content}"),
    }
}

/// Parses the model reply. Tolerates a code fence and prose around the object.
pub fn parse_evaluation(reply: &str, max_candidates: usize) -> Result<Evaluation> {
    let start = reply.find('{').context("the evaluator did not return an object")?;
    let end = reply.rfind('}').context("the evaluator did not return an object")?;
    if end < start {
        bail!("the evaluator returned a malformed object");
    }
    let evaluation: Evaluation = serde_json::from_str(&reply[start..=end])
        .context("the evaluator returned an object that does not match the shape")?;
    let mut evaluation = evaluation;
    evaluation.long_term.truncate(max_candidates);
    Ok(evaluation)
}

/// Calls the provider and parses the result. No writes happen here.
pub async fn evaluate<P: Provider>(
    provider: &P,
    model: &Model,
    prompt: &str,
    max_candidates: usize,
) -> Result<Evaluation> {
    let messages = vec![Message::User {
        content: prompt.to_string(),
        images: Vec::new(),
        timestamp: now_millis(),
    }];
    let tools = Vec::new();
    let request = ChatRequest {
        system_prompt: "You decide what belongs in each memory layer. Reply with one JSON object only.",
        messages: &messages,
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
    parse_evaluation(&text, max_candidates)
}

/// Applies one evaluation to the three layers.
///
/// Long-term operations land in `pending.jsonl` for review; L1/L2 are written
/// directly (they are session-scoped and can be edited from the UI). The cursor
/// advances only after all writes succeed.
pub fn apply(
    paths: &MemoryPaths,
    evaluation: &Evaluation,
    cursor: &mut EvalCursor,
    session_id: &str,
    turn: usize,
    message_index: usize,
    write_layers: bool,
) -> Result<ApplyOutcome> {
    let now = now_millis();
    let mut pending = Vec::new();
    let mut skip = evaluation.skip.clone();
    let known_ids: Vec<String> = store::read_jsonl::<MemoryEntry>(
        &paths.project.join(super::LONG_TERM_FILE),
    )
    .into_iter()
    .map(|entry| entry.id)
    .collect();

    for op in &evaluation.long_term {
        match op {
            LongTermOp::Add {
                text,
                kind,
                tags,
                scope,
            } => {
                let mut lines = vec![text.clone()];
                super::redact::filter_skips(&mut lines, &mut skip);
                if lines.is_empty() {
                    continue;
                }
                pending.push(MemoryEntry {
                    id: new_candidate_id(&pending),
                    text: text.clone(),
                    tags: tags.clone(),
                    created: now,
                    source: SourceRef {
                        session_id: session_id.to_string(),
                        date: today(),
                        turn,
                        kind: "extract".to_string(),
                    }
                    .as_legacy(),
                    scope: *scope,
                    kind: *kind,
                    ..MemoryEntry::default()
                });
            }
            LongTermOp::Update { id, text, .. } => {
                if !known_ids.contains(id) {
                    skip.push(SkipItem {
                        what: format!("update {id}"),
                        reason: "unknown id".to_string(),
                    });
                    continue;
                }
                let mut lines = vec![text.clone()];
                super::redact::filter_skips(&mut lines, &mut skip);
                if lines.is_empty() {
                    continue;
                }
                pending.push(MemoryEntry {
                    id: format!("u{now}-{}", pending.len()),
                    text: format!("[replace {id}] {text}"),
                    created: now,
                    source: SourceRef {
                        session_id: session_id.to_string(),
                        date: today(),
                        turn,
                        kind: "extract".to_string(),
                    }
                    .as_legacy(),
                    scope: MemoryScope::Project,
                    kind: MemoryKind::Fact,
                    ..MemoryEntry::default()
                });
            }
            LongTermOp::Delete { id, reason } => {
                if !known_ids.contains(id) {
                    skip.push(SkipItem {
                        what: format!("delete {id}"),
                        reason: "unknown id".to_string(),
                    });
                    continue;
                }
                skip.push(SkipItem {
                    what: format!("delete {id}"),
                    reason: if reason.is_empty() {
                        "needs manual review".to_string()
                    } else {
                        reason.clone()
                    },
                });
            }
        }
    }

    // Deletions are never automatic: a wrong delete loses history. They show up
    // in `skip` so a human can decide with `/memory forget <id>`.
    let staged = pending.len();
    if staged > 0 {
        let mut memory = Memory::load(paths.clone());
        memory.stage(pending)?;
    }

    if write_layers && let Some(patch) = &evaluation.session {
        let mut summary = store::read_session(paths, session_id)
            .unwrap_or_else(|| SessionMemory::new(session_id, now));
        let patch_holder = store::summary_from_patch(patch);
        store::merge_session_summary(&mut summary, &patch_holder);
        summary.updated = now;
        store::write_session(paths, &summary)?;
    }

    if write_layers && let Some(patch) = &evaluation.daily {
        let date = today();
        let mut daily = store::read_day(paths, &date);
        let mut highlights = patch.highlights.clone();
        let mut decisions = patch.decisions.clone();
        let mut carried = patch.carried_forward.clone();
        super::redact::filter_skips(&mut highlights, &mut skip);
        super::redact::filter_skips(&mut decisions, &mut skip);
        super::redact::filter_skips(&mut carried, &mut skip);
        DailyMemory::merge_lines(&mut daily.highlights, &highlights);
        DailyMemory::merge_lines(&mut daily.decisions, &decisions);
        DailyMemory::merge_lines(&mut daily.carried_forward, &carried);
        daily.sessions.push(DailySessionLine {
            session_id: session_id.to_string(),
            one_line: evaluation
                .session
                .as_ref()
                .and_then(|patch| patch.outcome.clone())
                .unwrap_or_default(),
        });
        daily.updated = now;
        store::write_day(paths, &daily)?;
    }

    // Skips are kept as a small audit file so a refused deletion or a secret is
    // visible from the CLI instead of vanishing with the notice.
    if !skip.is_empty() {
        let path = paths.project.join("skips.jsonl");
        let mut existing: Vec<SkipItem> = store::read_jsonl(&path);
        existing.extend(skip.iter().cloned());
        if existing.len() > 100 {
            existing.drain(..existing.len() - 100);
        }
        store::write_jsonl(&path, &existing)?;
    }

    cursor.last_session_id = session_id.to_string();
    cursor.last_turn = turn;
    cursor.last_message_index = message_index;
    cursor.last_eval_at = now;
    // This session's failure, if any, is over; failures from other sessions
    // that have gone stale are dropped at the same time.
    cursor.retry_queue.retain(|item| item.source != session_id);
    store::prune_retries(cursor);
    store::write_cursor(paths, cursor)?;
    Ok(ApplyOutcome { staged, skipped: skip })
}

fn new_candidate_id(existing: &[MemoryEntry]) -> String {
    let now = now_millis().unsigned_abs() % 1_000_000;
    (0..1_000)
        .map(|index| format!("e{now}-{index}"))
        .find(|id| !existing.iter().any(|entry| entry.id == *id))
        .unwrap_or_else(|| format!("e{now}-extra"))
}

fn today() -> String {
    let millis = now_millis();
    let days = millis.div_euclid(86_400_000);
    // Civil date from epoch days (Howard Hinnant's algorithm), UTC. Local date
    // would need a timezone crate; UTC is stable across machines and tests.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += if month <= 2 { 1 } else { 0 };
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;

    #[test]
    fn parses_a_full_evaluation() {
        let reply = r#"```json
{"long_term":[{"op":"add","text":"use cargo test","kind":"convention","tags":["build"]}],
 "session":{"goal":"fix bug","decisions":["use ports"],"key_turns":[{"turn":1,"note":"found root cause"}]},
 "daily":{"highlights":["0x200 was the cause"]},
 "skip":[{"what":"task state","reason":"not durable"}]}
```"#;
        let evaluation = parse_evaluation(reply, 8).unwrap();
        assert_eq!(evaluation.long_term.len(), 1);
        assert_eq!(evaluation.session.unwrap().goal.as_deref(), Some("fix bug"));
        assert_eq!(evaluation.daily.unwrap().highlights.len(), 1);
        assert_eq!(evaluation.skip.len(), 1);
    }

    #[test]
    fn an_unknown_update_id_is_skipped_not_written() {
        let root = temp_dir("memory-eval-unknown");
        let paths = MemoryPaths::new(&root, &root.join("config"));
        let evaluation = Evaluation {
            long_term: vec![LongTermOp::Update {
                id: "nope".to_string(),
                text: "x".to_string(),
                kind: None,
                tags: None,
            }],
            ..Evaluation::default()
        };
        let mut cursor = EvalCursor::default();
        let outcome = apply(&paths, &evaluation, &mut cursor, "s1", 1, 2, true).unwrap();
        assert!(outcome.skipped.iter().any(|item| item.reason.contains("unknown id")));
        assert_eq!(cursor.last_turn, 1);
    }

    #[test]
    fn turn_mode_fires_once_every_n_user_turns() {
        // The interval is counted in user turns at a task boundary, so a task
        // that has not reached the Nth turn is skipped and its messages are
        // carried to the next one.
        assert!(!should_evaluate(EvalMode::Turn, true, 1, 3));
        assert!(!should_evaluate(EvalMode::Turn, true, 2, 3));
        assert!(should_evaluate(EvalMode::Turn, true, 3, 3));
        assert!(should_evaluate(EvalMode::Turn, true, 6, 3));
        // Mid-run boundaries belong to `Turn` only through the turn count; a
        // task end is what actually triggers the write.
        assert!(!should_evaluate(EvalMode::Turn, false, 3, 3));
        assert!(!should_evaluate(EvalMode::Turn, true, 0, 3));
    }

    #[test]
    fn off_mode_never_fires_and_task_fires_on_end() {
        assert!(!should_evaluate(EvalMode::Off, true, 9, 3));
        assert!(!should_evaluate(EvalMode::Task, false, 9, 3));
        assert!(should_evaluate(EvalMode::Task, true, 9, 3));
    }

    #[test]
    fn only_messages_after_the_cursor_are_new() {
        let messages: Vec<Message> = (0..5)
            .map(|index| Message::User {
                content: format!("m{index}"),
                images: Vec::new(),
                timestamp: 0,
            })
            .collect();
        let mut cursor = EvalCursor::default();
        assert_eq!(new_messages(&cursor, "s1", &messages).len(), 5);

        cursor.last_session_id = "s1".to_string();
        cursor.last_message_index = 3;
        assert_eq!(new_messages(&cursor, "s1", &messages).len(), 2);

        // Another session's cursor does not apply.
        assert_eq!(new_messages(&cursor, "s2", &messages).len(), 5);

        // Compaction shrank the transcript: the old index is meaningless and
        // slicing it would hand the evaluator an empty window.
        cursor.last_message_index = 9;
        assert_eq!(new_messages(&cursor, "s1", &messages).len(), 5);
    }

    #[test]
    fn user_turns_are_counted_from_the_transcript() {
        let messages = vec![
            Message::User {
                content: "first".to_string(),
                images: Vec::new(),
                timestamp: 0,
            },
            Message::System {
                content: "not a turn".to_string(),
                timestamp: 0,
            },
            Message::User {
                content: "second".to_string(),
                images: Vec::new(),
                timestamp: 0,
            },
        ];
        assert_eq!(count_user_turns(&messages), 2);
        assert_eq!(count_user_turns(&[]), 0);
    }

    #[test]
    fn secrets_are_refused_before_staging() {
        let root = temp_dir("memory-eval-redact");
        let paths = MemoryPaths::new(&root, &root.join("config"));
        let evaluation = Evaluation {
            long_term: vec![LongTermOp::Add {
                text: "the token is sk-abcdefghijklmnopqrstuvwxyz".to_string(),
                kind: MemoryKind::Fact,
                tags: Vec::new(),
                scope: MemoryScope::Project,
            }],
            ..Evaluation::default()
        };
        let mut cursor = EvalCursor::default();
        let outcome = apply(&paths, &evaluation, &mut cursor, "s1", 1, 2, true).unwrap();
        assert!(outcome.skipped.iter().any(|item| item.reason.contains("credential")));
        assert_eq!(outcome.staged, 0, "no secret reaches pending.jsonl");
    }

    #[test]
    fn a_run_that_may_not_write_layers_still_stages_candidates() {
        let root = temp_dir("memory-eval-no-layers");
        let paths = MemoryPaths::new(&root, &root.join("config"));
        let evaluation = Evaluation {
            long_term: vec![LongTermOp::Add {
                text: "this project builds with cargo test".to_string(),
                kind: MemoryKind::Convention,
                tags: Vec::new(),
                scope: MemoryScope::Project,
            }],
            session: Some(crate::memory::SessionPatch {
                goal: Some("fix the input".to_string()),
                ..crate::memory::SessionPatch::default()
            }),
            daily: Some(crate::memory::DailyPatch {
                highlights: vec!["0x200 was the leak".to_string()],
                ..crate::memory::DailyPatch::default()
            }),
            ..Evaluation::default()
        };
        let mut cursor = EvalCursor::default();
        let outcome = apply(&paths, &evaluation, &mut cursor, "s1", 1, 2, false).unwrap();

        // The candidate queue is a review list, not a memory layer: the write
        // switch that governs L1/L2 does not stop it.
        assert_eq!(outcome.staged, 1);
        assert!(store::read_session(&paths, "s1").is_none());
        assert!(store::read_day(&paths, &today()).sessions.is_empty());
        assert!(
            !store::day_path(&paths, &today()).exists(),
            "no day file is created when the layers may not be written"
        );
    }

    #[test]
    fn a_successful_apply_clears_this_sessions_failure_only() {
        let root = temp_dir("memory-eval-retry-clear");
        let paths = MemoryPaths::new(&root, &root.join("config"));
        store::record_retry(&paths, "s1", "provider exploded").unwrap();
        store::record_retry(&paths, "s2", "another session").unwrap();

        let mut cursor = store::read_cursor(&paths);
        apply(&paths, &Evaluation::default(), &mut cursor, "s1", 1, 2, true).unwrap();

        let after = store::read_cursor(&paths);
        assert!(
            !after.retry_queue.iter().any(|item| item.source == "s1"),
            "a successful write means this session no longer needs a retry"
        );
        assert!(
            after.retry_queue.iter().any(|item| item.source == "s2"),
            "another session's failure is not this one's to clear"
        );
    }

    #[test]
    fn malformed_json_is_refused() {
        assert!(parse_evaluation("no json here", 8).is_err());
        assert!(parse_evaluation(r#"{"long_term":"not an array"}"#, 8).is_err());
    }

}
