//! Entry points: load settings and session, then run one-shot mode or the TUI.

use std::io::{self, BufRead, IsTerminal, Write};
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::agent::summary::summarize_call;
use crate::agent::{AgentConfig, AgentContext, AgentEvent, AgentListener, run_agent_loop};
use crate::ai::AnyProvider;
use crate::ai::types::{AssistantMessage, Message, ToolCall, now_millis};
use crate::channel::LineChannel;
use crate::config::{Config, Mode};
use crate::ports::channel::ChannelPort as _;
use crate::ports::channel::UiEvent;
use crate::session::SessionManager;
use crate::settings::Settings;
use crate::tools::{ToolOutput, ToolRegistry};

/// Writes one line to stdout, ignoring a closed pipe.
///
/// `println!` panics when stdout is gone, and stdout being gone is normal:
/// `wind-pi --mode json … | head -1` closes the pipe while the run continues.
/// A downstream reader that stopped listening is not a reason to print a panic
/// and exit 101, so every write on the stdout path goes through here.
fn emit_line(text: &str) {
    let mut out = io::stdout();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

/// Writes text without a newline, for streamed deltas.
fn emit_text(text: &str) {
    let mut out = io::stdout();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

/// [`emit_line`] with `println!`-style formatting.
///
/// It exists so the JSON lines below read like the `println!` they replaced
/// without inheriting the panic on a closed pipe.
macro_rules! emit {
    ($($arg:tt)*) => {
        emit_line(&format!($($arg)*))
    };
}

/// Runs the configured invocation.
pub async fn run(config: Config, mut settings: Settings) -> Result<()> {
    let mut trust = crate::trust::Trust::load();
    let project_resources = crate::trust::project_resources(&config.cwd);
    let trusted = match config.approve {
        Some(approve) => {
            if let Err(error) = trust.set(&config.cwd, approve) {
                eprintln!("wind-pi: warning: could not save the trust decision: {error:#}");
            }
            approve
        }
        None => trust.decision(&config.cwd).unwrap_or(false),
    };
    if !trusted && !project_resources.is_empty() {
        eprintln!(
            "wind-pi: warning: {} project resource(s) found but not loaded; re-run with --approve or use /trust to load them",
            project_resources.len()
        );
    }
    // `main` loaded the settings the trust decision allows and applied the
    // environment; only this run's flags are layered on top.
    config.overrides.apply(&mut settings);

    let crate::assembly::Assembled {
        store,
        faces,
        session,
        tools,
        plugins,
        provider,
        resources,
        mut memory,
        mcp: mcp_reports,
        components: component_reports,
        notices,
        system_prompt,
        messages,
    } = crate::assembly::assemble(&config, &settings, trusted).await?;

    match config.mode {
        Mode::Json => {
            run_json(
                RunContext {
                    config: &config,
                    settings: &settings,
                    provider: provider.as_ref(),
                    tools: tools.as_ref(),
                    faces: faces.clone(),
                },
                session,
                system_prompt,
                messages,
            )
            .await
        }
        Mode::Rpc => {
            run_rpc(
                RpcContext {
                    config: config.clone(),
                    settings: settings.clone(),
                    provider: provider.clone(),
                    tools: tools.clone(),
                    faces: faces.clone(),
                },
                session,
                system_prompt,
                messages,
            )
            .await
        }
        Mode::Text => match config.prompt.clone() {
            Some(prompt) => {
                run_once(
                    RunContext {
                        config: &config,
                        settings: &settings,
                        provider: provider.as_ref(),
                        tools: tools.as_ref(),
                        faces: faces.clone(),
                    },
                    system_prompt,
                    messages,
                    session,
                    prompt,
                    &mut memory,
                )
                .await
            }
            None => {
                if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                    bail!(
                        "the interactive TUI needs a terminal; run it from a terminal window, or pass a \
                         prompt: wind-pi \"...\""
                    );
                }
                crate::tui::run(crate::tui::TuiSession {
                    config,
                    settings,
                    tools,
                    plugins,
                    provider,
                    store,
                    faces,
                    notices,
                    session,
                    system_prompt,
                    messages,
                    resources,
                    memory,
                    trusted,
                    mcp: mcp_reports,
                    components: component_reports,
                })
                .await
            }
        },
    }
}

struct RunContext<'a> {
    config: &'a Config,
    settings: &'a Settings,
    provider: &'a AnyProvider,
    tools: &'a ToolRegistry,
    faces: Arc<wind_pi_kern::Registry>,
}

async fn run_once(
    context: RunContext<'_>,
    system_prompt: String,
    messages: Vec<Message>,
    session: Option<SessionManager>,
    prompt: String,
    memory: &mut wind_pi_feat::memory::Memory,
) -> Result<()> {
    let RunContext {
        config,
        settings,
        provider,
        tools,
        faces,
    } = context;
    if let Some(command) = prompt.strip_prefix('!') {
        let tool_context = crate::tools::ToolContext::new(config.cwd.clone());
        let output = tools
            .execute(
                "bash",
                &serde_json::json!({ "command": command.trim() }),
                &tool_context,
            )
            .await;
        emit_text(&output.text);
        if !output.text.ends_with('\n') {
            emit_text("\n");
        }
        if output.is_error {
            bail!("command failed");
        }
        return Ok(());
    }
    if settings.api_key.trim().is_empty() {
        bail!(
            "missing API key: run `wind-pi config set api-key <key>`, set WIND_PI_API_KEY, or pass --api-key"
        );
    }
    let input = crate::input::expand(&config.cwd, &prompt);
    let agent_config = AgentConfig {
        system_prompt,
        max_turns: settings.max_turns,
        cwd: config.cwd.clone(),
        cancel: CancellationToken::new(),
        context_tokens: settings.context_budget(),
        approval: None,
        grants: crate::tools::Grants::new(),
        questions: None,
        queue: crate::agent::MessageQueue::new(),
        compaction: settings.compaction.clone(),
        reflector: config.reflector,
        budget_face: faces
            .resolve_typed_arc::<dyn wind_pi_kern::ports::budget::BudgetPort>("budget"),
        reflector_face: faces
            .resolve_typed_arc::<dyn wind_pi_kern::ports::reflector::ReflectorPort>("reflector"),
        hook_registry: Some(faces.clone()),
        plan_driver: None,
        goal_loop: None,
    };
    let mut context = AgentContext::new();
    context.messages = messages;
    let model = settings.to_model();
    let mut listener = ConsoleListener {
        verbose: config.verbose,
        session: session.map(Mutex::new),
        channel: LineChannel::text(),
    };

    if settings.compaction.enabled {
        match crate::compaction::maybe_compact(
            provider,
            &model,
            &mut context.messages,
            listener.session.as_ref(),
            &settings.compaction,
            settings.context_budget(),
        )
        .await
        {
            Ok(Some(outcome)) => eprintln!(
                "[compacted {} -> {} messages]",
                outcome.messages_before, outcome.messages_after
            ),
            Ok(None) => {}
            Err(error) => eprintln!("wind-pi: warning: compaction failed: {error:#}"),
        }
    }

    let user = Message::User {
        content: input.text,
        images: input.images,
        timestamp: now_millis(),
    };
    if let Some(session) = &listener.session {
        let mut guard = session.lock().expect("session lock");
        guard.append_message(user.clone())?;
        crate::assembly::report_fork(&mut guard);
    }
    context.messages.push(user);

    let outcome = run_agent_loop(
        provider,
        &model,
        tools,
        &agent_config,
        &mut context,
        &mut listener,
    )
    .await;
    // The one-shot mode has no slash command, so the end of the run is the only
    // moment it can keep what was learned. One evaluator covers every layer:
    // L3 candidates are staged for review, L1/L2 are written when the settings
    // allow, and a compaction boundary is just another trigger.
    let eval_mode = wind_pi_feat::memory::eval::EvalMode::parse(&settings.memory.eval_mode);
    if outcome.is_ok()
        && !memory.is_disabled()
        && eval_mode != wind_pi_feat::memory::eval::EvalMode::Off
    {
        // The session is owned by the listener by now; the guard is dropped
        // before the await below.
        let session_id = match listener.session.as_ref() {
            Some(session) => {
                let guard = session.lock().expect("session lock");
                guard
                    .path()
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("one-shot")
                    .to_string()
            }
            None => "one-shot".to_string(),
        };
        let paths = crate::memory::MemoryPaths::for_cwd(&config.cwd);
        let mut cursor = crate::memory::store::read_cursor(&paths);
        // A one-shot run has no next turn, so it evaluates the whole
        // transcript; the cursor is still advanced by the same absolute index
        // an interactive session uses.
        let fresh =
            crate::memory::eval::new_messages(&cursor, &session_id, &context.messages);
        let turn = if cursor.last_session_id == session_id {
            cursor.last_turn + 1
        } else {
            1
        };
        let session = crate::memory::store::read_session(&paths, &session_id);
        let known: Vec<String> = crate::memory::store::read_jsonl::<
            crate::memory::MemoryEntry,
        >(&paths.project.join("long-term.jsonl"))
        .into_iter()
        .take(50)
        .map(|entry| format!("[{}] {} ({})", entry.id, entry.text, entry.kind.as_str()))
        .collect();
        let prompt = crate::memory::eval::build_prompt(
            fresh,
            session.as_ref(),
            None,
            &known,
            8,
            settings.context_budget() / 8,
        );
        match crate::memory::eval::evaluate(provider, &model, &prompt, 8).await {
            Ok(evaluation) => {
                match crate::memory::eval::apply(
                    &paths,
                    &evaluation,
                    &mut cursor,
                    &session_id,
                    turn,
                    context.messages.len(),
                    settings.memory.auto_write_session_daily,
                ) {
                    Ok(outcome) if outcome.staged > 0 => eprintln!(
                        "[{} memory candidate(s) staged; review with `wind-pi memory pending`]",
                        outcome.staged
                    ),
                    Ok(_) => {}
                    Err(error) => {
                        let _ = crate::memory::store::record_retry(
                            &paths,
                            &session_id,
                            &format!("{error:#}"),
                        );
                        eprintln!("wind-pi: warning: memory evaluation failed: {error:#}")
                    }
                }
            }
            Err(error) => {
                let _ = crate::memory::store::record_retry(
                    &paths,
                    &session_id,
                    &format!("{error:#}"),
                );
                eprintln!("wind-pi: warning: memory evaluation failed: {error:#}")
            }
        }
    }
    outcome
}

/// Writes streamed text to stdout, tool progress to stderr, and messages to
/// the session file.
struct ConsoleListener {
    verbose: bool,
    session: Option<Mutex<SessionManager>>,
    channel: LineChannel,
}

impl AgentListener for ConsoleListener {
    fn on_text_delta(&mut self, delta: &str) {
        let _ = self.channel.send(&UiEvent {
            kind: "delta".to_string(),
            text: delta.to_string(),
        });
    }

    fn on_assistant_message(&mut self, message: &AssistantMessage) {
        if message.tool_calls().is_empty() {
            emit_text("\n");
            if message.usage.total() > 0 {
                eprintln!("[{}]", message.usage.summary());
            }
        }
    }

    fn on_message(&mut self, message: &Message) {
        if let Some(session) = &self.session
            && let Ok(mut guard) = session.lock()
        {
            match guard.append_message(message.clone()) {
                Ok(()) => crate::assembly::report_fork(&mut guard),
                Err(error) => {
                    eprintln!("wind-pi: warning: could not save the session: {error:#}");
                }
            }
        }
    }

    fn on_tool_start(&mut self, call: &ToolCall) {
        eprintln!("→ {}", summarize_call(call));
    }

    fn on_tool_end(&mut self, call: &ToolCall, output: &ToolOutput) {
        let status = if output.is_error { "error" } else { "ok" };
        eprintln!("← {} ({status})", call.name);
        if self.verbose && !output.text.is_empty() {
            eprintln!("{}", output.text);
        }
    }
}

/// `--mode json`: session header followed by JSONL agent events.
async fn run_json(
    context: RunContext<'_>,
    session: Option<SessionManager>,
    system_prompt: String,
    messages: Vec<Message>,
) -> Result<()> {
    let RunContext {
        config,
        settings,
        provider,
        tools,
        faces,
    } = context;
    let Some(prompt) = config.prompt.clone() else {
        bail!("json mode requires a prompt");
    };
    if settings.api_key.trim().is_empty() {
        bail!(
            "missing API key: run `wind-pi config set api-key <key>`, set WIND_PI_API_KEY, or pass --api-key"
        );
    }
    let session = session.map(Mutex::new);
    if let Some(session) = &session {
        let header = serde_json::to_string(&session.lock().expect("session lock").header())
            .context("could not encode the session header")?;
        emit_line(&header);
    }

    let mut agent_context = AgentContext { messages };
    let input = crate::input::expand(&config.cwd, &prompt);
    let user = Message::User {
        content: input.text,
        images: input.images,
        timestamp: now_millis(),
    };
    if let Some(session) = &session {
        session
            .lock()
            .expect("session lock")
            .append_message(user.clone())?;
    }
    agent_context.messages.push(user);

    let model = settings.to_model();
    let agent_config = AgentConfig {
        system_prompt,
        max_turns: settings.max_turns,
        cwd: config.cwd.clone(),
        cancel: CancellationToken::new(),
        context_tokens: settings.context_budget(),
        approval: None,
        grants: crate::tools::Grants::new(),
        questions: None,
        queue: crate::agent::MessageQueue::new(),
        compaction: settings.compaction.clone(),
        reflector: config.reflector,
        budget_face: faces
            .resolve_typed_arc::<dyn wind_pi_kern::ports::budget::BudgetPort>("budget"),
        reflector_face: faces
            .resolve_typed_arc::<dyn wind_pi_kern::ports::reflector::ReflectorPort>("reflector"),
        hook_registry: Some(faces.clone()),
        plan_driver: None,
        goal_loop: None,
    };
    if settings.compaction.enabled
        && let Err(error) = crate::compaction::maybe_compact(
            provider,
            &model,
            &mut agent_context.messages,
            session.as_ref(),
            &settings.compaction,
            settings.context_budget(),
        )
        .await
    {
        eprintln!("wind-pi: warning: compaction failed: {error:#}");
    }

    let mut listener = JsonListener::new(session.as_ref(), LineChannel::json());
    run_agent_loop(
        provider,
        &model,
        tools,
        &agent_config,
        &mut agent_context,
        &mut listener,
    )
    .await
}

/// Commands and state for `--mode rpc`.
struct RpcContext {
    config: Config,
    settings: Settings,
    provider: Arc<AnyProvider>,
    tools: Arc<ToolRegistry>,
    faces: Arc<wind_pi_kern::Registry>,
}

/// `--mode rpc`: JSONL commands on stdin, JSONL events on stdout. A prompt
/// runs in the background so abort, steer, and follow_up work while it runs.
async fn run_rpc(
    context: RpcContext,
    session: Option<SessionManager>,
    system_prompt: String,
    messages: Vec<Message>,
) -> Result<()> {
    let RpcContext {
        config,
        settings,
        provider,
        tools,
        faces,
    } = context;
    if settings.api_key.trim().is_empty() {
        bail!(
            "missing API key: run `wind-pi config set api-key <key>`, set WIND_PI_API_KEY, or pass --api-key"
        );
    }
    let session = session.map(|session| Arc::new(Mutex::new(session)));
    let agent_context = Arc::new(tokio::sync::Mutex::new(AgentContext { messages }));
    let queue = crate::agent::MessageQueue::new();
    let running = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut cancel: Option<CancellationToken> = None;
    let model = settings.to_model();
    let system_prompt = Arc::new(system_prompt);

    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let line = line.context("failed to read stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        let command: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(error) => {
                emit!(
                    "{}",
                    json!({
                        "type": "response",
                        "success": false,
                        "error": format!("invalid command: {error}"),
                    })
                );
                continue;
            }
        };
        let command_type = command
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let message_text = command
            .get("message")
            .or_else(|| command.get("text"))
            .and_then(Value::as_str)
            .map(str::to_string);
        match command_type.as_str() {
            "prompt" => {
                let Some(message) = message_text else {
                    emit!(
                        "{}",
                        json!({
                            "type": "response",
                            "command": "prompt",
                            "success": false,
                            "error": "prompt needs a message",
                        })
                    );
                    continue;
                };
                if running.load(std::sync::atomic::Ordering::SeqCst) {
                    emit!(
                        "{}",
                        json!({
                            "type": "response",
                            "command": "prompt",
                            "success": false,
                            "error": "a prompt is already running; send abort first",
                        })
                    );
                    continue;
                }
                let user = Message::User {
                    content: message,
                    images: Vec::new(),
                    timestamp: now_millis(),
                };
                if let Some(session) = &session {
                    session
                        .lock()
                        .expect("session lock")
                        .append_message(user.clone())?;
                }
                {
                    let mut guard = agent_context.lock().await;
                    guard.messages.push(user);
                    if settings.compaction.enabled {
                        let _ = crate::compaction::maybe_compact(
                            &*provider,
                            &model,
                            &mut guard.messages,
                            session.as_deref(),
                            &settings.compaction,
                            settings.context_budget(),
                        )
                        .await;
                    }
                }
                let token = CancellationToken::new();
                cancel = Some(token.clone());
                running.store(true, std::sync::atomic::Ordering::SeqCst);
                let agent_config = AgentConfig {
                    system_prompt: (*system_prompt).clone(),
                    max_turns: settings.max_turns,
                    cwd: config.cwd.clone(),
                    cancel: token,
                    context_tokens: settings.context_budget(),
                    approval: None,
                    grants: crate::tools::Grants::new(),
                    questions: None,
                    queue: queue.clone(),
                    compaction: settings.compaction.clone(),
                    reflector: config.reflector,
                    budget_face: faces
                        .resolve_typed_arc::<dyn wind_pi_kern::ports::budget::BudgetPort>("budget"),
                    reflector_face: faces
                        .resolve_typed_arc::<dyn wind_pi_kern::ports::reflector::ReflectorPort>(
                            "reflector",
                        ),
                    hook_registry: Some(faces.clone()),
                    plan_driver: None,
                    goal_loop: None,
                };
                let provider = provider.clone();
                let tools = tools.clone();
                let agent_context = agent_context.clone();
                let session = session.clone();
                let running = running.clone();
                let model = model.clone();
                tokio::spawn(async move {
                    let mut listener = JsonListener::new(session.as_deref(), LineChannel::rpc());
                    let mut guard = agent_context.lock().await;
                    let result = run_agent_loop(
                        &*provider,
                        &model,
                        &tools,
                        &agent_config,
                        &mut guard,
                        &mut listener,
                    )
                    .await;
                    running.store(false, std::sync::atomic::Ordering::SeqCst);
                    match result {
                        Ok(()) => emit!(
                            "{}",
                            json!({ "type": "response", "command": "prompt", "success": true })
                        ),
                        Err(error) => emit!(
                            "{}",
                            json!({
                                "type": "response",
                                "command": "prompt",
                                "success": false,
                                "error": format!("{error:#}"),
                            })
                        ),
                    }
                });
            }
            "abort" => {
                let aborted = match &cancel {
                    Some(token) => {
                        token.cancel();
                        true
                    }
                    None => false,
                };
                emit!(
                    "{}",
                    json!({
                        "type": "response",
                        "command": "abort",
                        "success": aborted,
                        "error": if aborted { Value::Null } else { json!("no prompt is running") },
                    })
                );
            }
            "steer" | "follow_up" => {
                let Some(message) = message_text else {
                    emit!(
                        "{}",
                        json!({
                            "type": "response",
                            "command": command_type,
                            "success": false,
                            "error": "steer and follow_up need a message",
                        })
                    );
                    continue;
                };
                let user = Message::User {
                    content: message,
                    images: Vec::new(),
                    timestamp: now_millis(),
                };
                if command_type == "steer" {
                    queue.steer(user);
                } else {
                    queue.follow_up(user);
                }
                emit!(
                    "{}",
                    json!({ "type": "response", "command": command_type, "success": true })
                );
            }
            "shutdown" => {
                if let Some(token) = &cancel {
                    token.cancel();
                }
                emit!(
                    "{}",
                    json!({ "type": "response", "command": "shutdown", "success": true })
                );
                return Ok(());
            }
            other => {
                emit!(
                    "{}",
                    json!({
                        "type": "response",
                        "command": other,
                        "success": false,
                        "error": "unknown command",
                    })
                );
            }
        }
    }
    Ok(())
}

/// Emits pi-shaped JSONL events and records messages to the session.
struct JsonListener<'a> {
    session: Option<&'a Mutex<SessionManager>>,
    channel: LineChannel,
}

impl<'a> JsonListener<'a> {
    fn new(session: Option<&'a Mutex<SessionManager>>, channel: LineChannel) -> Self {
        Self { session, channel }
    }
}

impl AgentListener for JsonListener<'_> {
    fn on_event(&mut self, event: AgentEvent<'_>) {
        if let Some(value) = event_json(&event) {
            let _ = self.channel.send(&UiEvent {
                kind: "json".to_string(),
                text: value.to_string(),
            });
        }
        if let AgentEvent::MessageEnd { message } = event
            && let Some(session) = self.session
            && let Ok(mut guard) = session.lock()
            && guard.append_message(message.clone()).is_ok()
        {
            crate::assembly::report_fork(&mut guard);
        }
    }
}

/// One `json`/`rpc` line for an agent event; streaming deltas are the only
/// events with no line of their own.
fn event_json(event: &AgentEvent<'_>) -> Option<Value> {
    match event {
        AgentEvent::AgentStart => Some(json!({ "type": "agent_start" })),
        AgentEvent::TurnStart { turn } => Some(json!({ "type": "turn_start", "turn": turn })),
        AgentEvent::TextDelta { delta } => Some(json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": delta },
        })),
        AgentEvent::ThinkingDelta { delta } => Some(json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "thinking_delta", "contentIndex": 0, "delta": delta },
        })),
        AgentEvent::MessageStart { message } => {
            Some(json!({ "type": "message_start", "message": message }))
        }
        AgentEvent::MessageEnd { message } => {
            Some(json!({ "type": "message_end", "message": message }))
        }
        AgentEvent::ToolExecutionStart { call } => Some(json!({
            "type": "tool_execution_start",
            "toolCallId": call.id,
            "toolName": call.name,
            "args": call.arguments,
        })),
        AgentEvent::ToolExecutionEnd { call, output } => Some(json!({
            "type": "tool_execution_end",
            "toolCallId": call.id,
            "toolName": call.name,
            "result": output.text,
            "isError": output.is_error,
        })),
        AgentEvent::TurnEnd {
            message,
            tool_results,
        } => {
            let assistant = Message::Assistant((*message).clone());
            Some(json!({
                "type": "turn_end",
                "message": assistant,
                "toolResults": tool_results,
            }))
        }
        AgentEvent::PlanStep { id, title, done } => Some(json!({
            "type": "plan_step", "id": id, "title": title, "done": done,
        })),
        AgentEvent::PlanVerdict { verdict } => Some(json!({
            "type": "plan_verdict", "verdict": verdict,
        })),
        AgentEvent::PlanReplanned { revision, reason } => Some(json!({
            "type": "plan_replanned", "revision": revision, "reason": reason,
        })),
        AgentEvent::GoalOutcome { outcome } => Some(json!({
            "type": "goal_outcome", "outcome": outcome,
        })),
        AgentEvent::AgentEnd => Some(json!({ "type": "agent_end" })),
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;

    /// Mirrors the wiring in `run`: the same two calls decide where sessions go.
    #[test]
    fn default_session_directory_follows_the_working_directory() {
        let cwd = crate::test_support::temp_dir("cli-sessions");
        let dir = crate::assembly::writable_sessions_dir(
            SessionManager::default_sessions_dir(&cwd),
            &cwd,
        );
        assert_eq!(dir, cwd.join("sessions"));
        let session = SessionManager::create(&cwd, &dir, None).unwrap();
        assert_eq!(session.path().parent(), Some(dir.as_path()));
        let name = session
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(name.starts_with(&crate::session::today_stamp()), "{name}");
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// Run output has to stay inside the working directory, under a dated folder:
    /// `<cwd>/reports/<YYYY-MM-DD>`.
    #[test]
    fn report_dir_is_dated_inside_the_working_directory() {
        assert_eq!(
            crate::assembly::report_dir(std::path::Path::new("work"))
                .parent()
                .and_then(|p| p.parent()),
            Some(std::path::Path::new("work"))
        );
    }

    #[test]
    fn the_default_store_is_sqlite() {
        let crate::config::Invocation::Run(config) =
            crate::config::parse(Vec::<String>::new()).unwrap()
        else {
            panic!("no arguments is a run");
        };
        assert_eq!(config.store, crate::config::StoreChoice::Sqlite);
    }

    /// `--store sqlite` must pick the database backend and create it inside
    /// the session directory, with no per-session file.
    #[test]
    fn the_store_choice_selects_the_backend() {
        let dir = crate::test_support::temp_dir("cli-store-choice");
        let crate::config::Invocation::Run(config) = crate::config::parse([
            "--store".to_string(),
            "sqlite".to_string(),
            "--session-dir".to_string(),
            dir.to_string_lossy().into_owned(),
        ])
        .unwrap() else {
            panic!("these arguments are a run");
        };
        let store = crate::assembly::session_store(&config, &dir).unwrap();
        let session = SessionManager::create_with(store.clone(), &config.cwd, None).unwrap();
        assert!(dir.join("sessions.db").is_file());
        assert!(store.location(session.id()).is_none());
        let reopened = SessionManager::open_with(store, session.id()).unwrap();
        assert_eq!(reopened.id(), session.id());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod json_tests {
    use super::*;

    #[test]
    fn emits_pi_shaped_events() {
        let message = Message::User {
            content: "hi".to_string(),
            images: Vec::new(),
            timestamp: 1,
        };
        let value = event_json(&AgentEvent::MessageEnd { message: &message }).unwrap();
        assert_eq!(value["type"], "message_end");
        assert_eq!(value["message"]["role"], "user");

        let call = ToolCall {
            id: "call_1".to_string(),
            name: "read".to_string(),
            arguments: json!({ "path": "a.txt" }),
            arguments_error: None,
        };
        let value = event_json(&AgentEvent::ToolExecutionStart { call: &call }).unwrap();
        assert_eq!(value["type"], "tool_execution_start");
        assert_eq!(value["toolCallId"], "call_1");
        let value = event_json(&AgentEvent::TextDelta { delta: "x" }).unwrap();
        assert_eq!(value["type"], "message_update");
        assert_eq!(value["assistantMessageEvent"]["type"], "text_delta");
        assert_eq!(value["assistantMessageEvent"]["delta"], "x");
        let value = event_json(&AgentEvent::ThinkingDelta { delta: "t" }).unwrap();
        assert_eq!(value["assistantMessageEvent"]["type"], "thinking_delta");
        assert_eq!(
            event_json(&AgentEvent::AgentEnd).unwrap()["type"],
            "agent_end"
        );
    }
}
