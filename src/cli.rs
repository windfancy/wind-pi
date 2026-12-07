//! Entry points: load settings and session, then run one-shot mode or the TUI.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::agent::summary::summarize_call;
use crate::agent::{AgentConfig, AgentContext, AgentEvent, AgentListener, run_agent_loop};
use crate::ai::AnyProvider;
use crate::ai::types::{AssistantMessage, Message, ToolCall, now_millis};
use crate::config::{Config, Mode, SessionChoice, StoreChoice};
use crate::prompt::{append_sections, build_system_prompt, load_context_files};
use crate::session::{JsonlStore, SessionManager, SessionStore, SqliteStore};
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

    let sessions_dir = match config.session_dir.clone() {
        Some(dir) => dir,
        None => writable_sessions_dir(
            SessionManager::default_sessions_dir(&config.cwd),
            &config.cwd,
        ),
    };
    // A fresh database on a directory that still holds JSONL sessions would
    // look like "all my sessions are gone". Import is explicit, so say so.
    let fresh_database =
        config.store == StoreChoice::Sqlite && !sessions_dir.join("sessions.db").exists();
    let legacy_sessions = if fresh_database {
        legacy_session_count(&sessions_dir)
    } else {
        0
    };
    let store = session_store(&config, &sessions_dir)?;
    let legacy_notice = (legacy_sessions > 0).then(|| {
        format!(
            "{legacy_sessions} JSONL session(s) in {} are not in the database; \
             run `wind-pi sessions import` to copy them",
            sessions_dir.display()
        )
    });
    if let Some(notice) = &legacy_notice {
        eprintln!("wind-pi: warning: {notice}");
    }
    let mut session = open_session(&config, &sessions_dir, store.clone())?;
    if let Some(name) = &config.session_name
        && let Some(session) = &mut session {
            session.set_name(name)?;
        }

    let mut mcp_reports: Vec<crate::mcp::ServerReport> = Vec::new();
    let mut component_reports: Vec<crate::wasm::ComponentReport> = Vec::new();
    let mut registry = if config.no_tools {
        ToolRegistry::new(Vec::new())
    } else {
        let registry = if config.no_builtin_tools {
            ToolRegistry::new(Vec::new())
        } else {
            ToolRegistry::coding_agent()
        };
        if !config.no_components {
            let dirs = component_dirs(&config, trusted);
            let data = report_dir(&config.cwd);
            let scope = crate::wasm::Scope {
                allow_any: config.allow_any,
                allow_private: config.allow_private,
                allow_hosts: config.allow_hosts.clone(),
                proxies: config.proxies.clone(),
                read_roots: config.read_roots.clone(),
                listen_any: config.listen_any,
                net_probe: config.net_probe.clone(),
                component_limits: config.component_limits.clone(),
            };
            let (wasm_tools, components) = crate::wasm::load_components_many_with_report(
                &dirs,
                data,
                &scope,
                config.allow_risk,
            );
            component_reports = components;
            registry.extend(wasm_tools);
        }
        registry
    };
    if !config.no_tools && !config.no_mcp {
        let config_dir = Settings::default_path()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let loaded = crate::mcp::load(&config.cwd, &config_dir, trusted).await;
        for warning in &loaded.warnings {
            eprintln!("wind-pi: warning: {warning}");
        }
        mcp_reports = loaded.servers;
        registry.extend(loaded.tools);
    }
    if !config.no_tools && !config.tools.is_empty() {
        let tools = normalized_selection(&config.tools);
        let (selected, warnings) = registry.select(&tools)?;
        registry = selected;
        for warning in warnings {
            eprintln!("warning: {warning}");
        }
    }
    let tools = Arc::new(registry);
    let provider = Arc::new(
        AnyProvider::for_model(
            settings.provider.as_deref(),
            &settings.base_url,
            &settings.model,
        )?
        // A key from `api_key_command` is the one credential that can be
        // fetched again, so an expired token no longer needs a restart.
        .with_refresh(settings.key_refresh(&config.cwd)),
    );
    let mut system_prompt = if let Some(custom) = &config.system_prompt {
        custom.clone()
    } else {
        session
            .as_ref()
            .and_then(SessionManager::system_prompt)
            .unwrap_or_else(|| {
                let context_files = if config.no_context_files {
                    Vec::new()
                } else {
                    load_context_files(&config.cwd)
                };
                build_system_prompt(&config.cwd, &tools.specs(), &context_files)
            })
    };
    for extra in &config.append_system_prompt {
        system_prompt.push_str("

");
        system_prompt.push_str(extra);
    }
    let resources = crate::resources::Resources::load(
        &crate::resources::LoadOptions::from_config(&config, trusted),
    );
    // Memory is opt-in: an unasked-for store would add prompt tokens on every
    // request, and a wrong fact is worse than a missing one.
    let memory = if config.memory {
        crate::memory::Memory::load(crate::memory::MemoryPaths::for_cwd(&config.cwd))
    } else {
        crate::memory::Memory::disabled()
    };
    append_sections(
        &mut system_prompt,
        [
            resources.prompt_section(),
            tools.prompt_section(),
            memory.prompt_section(settings.memory.inject_chars),
        ],
    );
    if let Some(session) = &mut session
        && session.system_prompt().is_none() {
            session.append_message(Message::System {
                content: system_prompt.clone(),
                timestamp: now_millis(),
            })?;
            report_fork(session);
        }
    let messages = session
        .as_ref()
        .map(SessionManager::messages)
        .unwrap_or_default();

    match config.mode {
        Mode::Json => {
            run_json(
                RunContext {
                    config: &config,
                    settings: &settings,
                    provider: provider.as_ref(),
                    tools: tools.as_ref(),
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
                    },
                    system_prompt,
                    messages,
                    session,
                    prompt,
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
                    provider,
                    store,
                    notices: legacy_notice.into_iter().collect(),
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

/// Falls back to `<cwd>/.wind-pi/sessions` when the configured directory cannot
/// be written (a blocked home directory looks writable until the first write).
fn writable_sessions_dir(preferred: std::path::PathBuf, cwd: &Path) -> std::path::PathBuf {
    let probe = |dir: &Path| {
        std::fs::create_dir_all(dir).is_ok()
            && std::fs::write(dir.join(format!(".write-probe-{}", std::process::id())), b"")
                .map(|()| {
                    let _ = std::fs::remove_file(dir.join(format!(".write-probe-{}", std::process::id())));
                })
                .is_ok()
    };
    if probe(&preferred) {
        return preferred;
    }
    let fallback = cwd.join(".wind-pi").join("sessions");
    if probe(&fallback) {
        eprintln!(
            "wind-pi: warning: cannot write {}; using {}",
            preferred.display(),
            fallback.display()
        );
        return fallback;
    }
    preferred
}

/// Component directories: explicit --components wins; otherwise the startup
/// directory's Component/components folders come first, then the config dir.
fn component_dirs(config: &Config, trusted: bool) -> Vec<std::path::PathBuf> {
    if let Some(dir) = &config.components_dir {
        return vec![dir.clone()];
    }
    let mut dirs = Vec::new();
    if trusted {
        for name in ["Component", "components"] {
            let dir = config.cwd.join(name);
            if dir.is_dir() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    let config_dir = component_dir("components");
    if config_dir.is_dir() && !dirs.contains(&config_dir) {
        dirs.push(config_dir);
    }
    dirs
}

/// Installed components, beside the wind-pi config file.
fn component_dir(name: &str) -> std::path::PathBuf {
    Settings::default_path()
        .parent()
        .map(|parent| parent.join(name))
        .unwrap_or_else(|| std::path::PathBuf::from(name))
}

/// Where run output other than sessions lands:
/// `<cwd>/reports/<YYYY-MM-DD>/<component id>/…`.
///
/// Component payloads (`raw/` downloads, job checkpoints, the audit stream) are
/// dated so a day's artefacts stay together and nothing accumulates in the
/// config directory.
fn report_dir(cwd: &Path) -> std::path::PathBuf {
    cwd.join("reports").join(crate::session::today_stamp())
}

/// Component ids are exposed under provider-safe names, so plain tool names
/// accept either form. Patterns keep their wildcards untouched.
fn normalized_selection(selection: &crate::tools::ToolSelection) -> crate::tools::ToolSelection {
    fn pattern(name: &str) -> String {
        if name.contains(['*', '?']) {
            name.to_string()
        } else {
            crate::wasm::provider_name(name)
        }
    }
    crate::tools::ToolSelection {
        plain: selection.plain.iter().map(|name| pattern(name)).collect(),
        add: selection.add.iter().map(|name| pattern(name)).collect(),
        remove: selection.remove.iter().map(|name| pattern(name)).collect(),
    }
}

/// Every `.jsonl` file directly inside a session directory.
fn legacy_session_count(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.path().extension().and_then(|extension| extension.to_str()) == Some("jsonl")
        })
        .count()
}

/// The session backend selected on the command line or in settings.
fn session_store(config: &Config, sessions_dir: &Path) -> Result<Arc<dyn SessionStore>> {
    match config.store {
        StoreChoice::Jsonl => Ok(Arc::new(JsonlStore::new(sessions_dir))),
        StoreChoice::Sqlite => Ok(Arc::new(SqliteStore::open(
            sessions_dir.join("sessions.db"),
        )?)),
    }
}

/// Opens or creates the session selected on the command line.
fn open_session(
    config: &Config,
    sessions_dir: &Path,
    store: Arc<dyn SessionStore>,
) -> Result<Option<SessionManager>> {
    // The backend is already built by the caller; the directory is kept for
    // the JSONL default and for the error path below.
    let _ = sessions_dir;
    let cwd = config.cwd.to_string_lossy();
    if config.fork.is_some() {
        let source_id = match &config.session {
            SessionChoice::Open(open) => store.find(&cwd, open)?,
            SessionChoice::None => bail!("--fork cannot be used with --no-session"),
            _ => store
                .last(&cwd)?
                .context("no session to fork in this directory")?,
        };
        let source = SessionManager::open_with(store.clone(), &source_id)?;
        return source.fork_to(store, &config.cwd).map(Some);
    }
    match &config.session {
        SessionChoice::None => Ok(None),
        SessionChoice::New => SessionManager::create_with(store, &config.cwd, None).map(Some),
        SessionChoice::Continue | SessionChoice::Resume => match store.last(&cwd)? {
            Some(id) => SessionManager::open_with(store, &id).map(Some),
            None => SessionManager::create_with(store, &config.cwd, None).map(Some),
        },
        SessionChoice::Open(reference) => {
            let id = store.find(&cwd, reference)?;
            SessionManager::open_with(store, &id).map(Some)
        }
    }
}

struct RunContext<'a> {
    config: &'a Config,
    settings: &'a Settings,
    provider: &'a AnyProvider,
    tools: &'a ToolRegistry,
}

async fn run_once(
    context: RunContext<'_>,
    system_prompt: String,
    messages: Vec<Message>,
    session: Option<SessionManager>,
    prompt: String,
) -> Result<()> {
    let RunContext {
        config,
        settings,
        provider,
        tools,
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
    };
    let mut context = AgentContext::new();
    context.messages = messages;
    let model = settings.to_model();
    let mut listener = ConsoleListener {
        verbose: config.verbose,
        session: session.map(Mutex::new),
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
        report_fork(&mut guard);
    }
    context.messages.push(user);

    run_agent_loop(
        provider,
        &model,
        tools,
        &agent_config,
        &mut context,
        &mut listener,
    )
    .await
}

/// Writes streamed text to stdout, tool progress to stderr, and messages to
/// the session file.
struct ConsoleListener {
    verbose: bool,
    session: Option<Mutex<SessionManager>>,
}

impl AgentListener for ConsoleListener {
    fn on_text_delta(&mut self, delta: &str) {
        emit_text(delta);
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
            && let Ok(mut guard) = session.lock() {
                match guard.append_message(message.clone()) {
                    Ok(()) => report_fork(&mut guard),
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

    let mut listener = JsonListener::new(session.as_ref());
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
                };
                let provider = provider.clone();
                let tools = tools.clone();
                let agent_context = agent_context.clone();
                let session = session.clone();
                let running = running.clone();
                let model = model.clone();
                tokio::spawn(async move {
                    let mut listener = JsonListener::new(session.as_deref());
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
    out: Box<dyn Write + Send>,
}

impl<'a> JsonListener<'a> {
    fn new(session: Option<&'a Mutex<SessionManager>>) -> Self {
        Self {
            session,
            out: Box::new(io::stdout()),
        }
    }
}

impl AgentListener for JsonListener<'_> {
    fn on_event(&mut self, event: AgentEvent<'_>) {
        if let Some(value) = event_json(&event) {
            let _ = writeln!(self.out, "{value}");
        }
        if let AgentEvent::MessageEnd { message } = event
            && let Some(session) = self.session
            && let Ok(mut guard) = session.lock()
            && guard.append_message(message.clone()).is_ok()
        {
            report_fork(&mut guard);
        }
    }
}

/// Reports a write that moved to a fork because another instance changed the
/// session first. The non-interactive modes have no notice channel, so this
/// goes to stderr; the transcript continues in the new session either way.
fn report_fork(manager: &mut SessionManager) {
    let Some(notice) = manager.take_fork_notice() else {
        return;
    };
    eprintln!(
        "wind-pi: note: another instance changed session {}; continued in {}",
        short_session_id(&notice.from),
        short_session_id(&notice.to)
    );
}

fn short_session_id(id: &str) -> String {
    id.chars().take(8).collect()
}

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
        let dir = writable_sessions_dir(SessionManager::default_sessions_dir(&cwd), &cwd);
        assert_eq!(dir, cwd.join("sessions"));
        let session = SessionManager::create(&cwd, &dir, None).unwrap();
        assert_eq!(session.path().parent(), Some(dir.as_path()));
        let name = session.path().file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(&crate::session::today_stamp()), "{name}");
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// Run output has to stay inside the working directory, under a dated folder:
    /// `<cwd>/reports/<YYYY-MM-DD>`.
    #[test]
    fn report_dir_is_dated_inside_the_working_directory() {
        let cwd = Path::new("work");
        let dir = report_dir(cwd);
        assert_eq!(dir.parent().and_then(|p| p.parent()), Some(cwd));
        assert_eq!(
            dir.parent().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new("reports"))
        );
        let date = dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("report folder is a UTF-8 date");
        assert_eq!(date.len(), 10, "date: {date}");
        assert_eq!(&date[4..5], "-", "date: {date}");
        assert_eq!(&date[7..8], "-", "date: {date}");
        assert!(
            date.chars().filter(|c| c.is_ascii_digit()).count() == 8,
            "date: {date}"
        );
        assert_eq!(date, crate::session::today_stamp());
    }

    #[test]
    fn the_default_store_is_sqlite() {
        let crate::config::Invocation::Run(config) =
            crate::config::parse(Vec::<String>::new()).unwrap()
        else {
            panic!("no arguments is a run");
        };
        assert_eq!(config.store, StoreChoice::Sqlite);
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
        .unwrap()
        else {
            panic!("these arguments are a run");
        };
        let store = session_store(&config, &dir).unwrap();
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
        assert_eq!(event_json(&AgentEvent::AgentEnd).unwrap()["type"], "agent_end");
    }
}
