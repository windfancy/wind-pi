//! TUI front end: terminal lifecycle, event loop, and the agent task bridge.

mod app;
pub mod channel;
mod editor;
mod markdown;
mod theme;
mod ui;

use std::io::{self, Stdout, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::Mutex;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio_util::sync::CancellationToken;

#[cfg(windows)]
use windows_sys::Win32::Foundation::HANDLE;
#[cfg(windows)]
use windows_sys::Win32::System::Console::{
    CONSOLE_FONT_INFOEX, COORD, ENABLE_ECHO_INPUT, ENABLE_EXTENDED_FLAGS, ENABLE_LINE_INPUT,
    ENABLE_MOUSE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_QUICK_EDIT_MODE,
    ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleCP, GetConsoleMode, GetConsoleOutputCP,
    GetCurrentConsoleFontEx, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCP,
    SetConsoleMode, SetConsoleOutputCP, SetCurrentConsoleFontEx,
};

use serde_json::Value;
use wind_pi_base::ai::AnyProvider;
use wind_pi_base::ai::types::{AssistantMessage, Message, ToolCall, now_millis};
use wind_pi_base::config::Config;
use wind_pi_base::session::SessionManager;
use wind_pi_base::settings::Settings;
use wind_pi_base::tools::{ApprovalHandle, QuestionHandle, ToolOutput, ToolRegistry};
use wind_pi_feat::agent::summary::summarize_call;
use wind_pi_feat::agent::{AgentConfig, AgentContext, AgentListener, run_agent_loop};
use wind_pi_kern::ports::channel::{ChannelPort, UiEvent as PortEvent};

use app::{Action, App, RestoredSession, UiEvent};
use channel::{RenderEvent, TuiChannel};
/// Everything the interactive interface needs for one run.
pub struct TuiSession {
    pub config: Config,
    pub settings: Settings,
    pub tools: Arc<ToolRegistry>,
    pub plugins: Arc<wind_pi_host::wasm::PluginManager>,
    pub provider: Arc<AnyProvider>,
    pub store: Arc<dyn wind_pi_base::session::SessionStore>,
    /// Typed plugin faces resolved once at assembly time.
    pub faces: Arc<wind_pi_kern::Registry>,
    /// Warnings produced before the interface starts, shown as notices.
    pub notices: Vec<String>,
    pub session: Option<SessionManager>,
    pub system_prompt: String,
    pub messages: Vec<Message>,
    pub resources: wind_pi_feat::resources::Resources,
    pub memory: wind_pi_feat::memory::Memory,
    pub trusted: bool,
    pub mcp: Vec<wind_pi_host::mcp::ServerReport>,
    pub components: Vec<wind_pi_host::wasm::ComponentReport>,
}

/// Runs the interactive interface until the user quits.
pub async fn run(input: TuiSession) -> Result<()> {
    let TuiSession {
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
        mcp,
        components,
    } = input;
    let mut trusted = trusted;
    let sessions_dir = config
        .session_dir
        .clone()
        .unwrap_or_else(|| SessionManager::default_sessions_dir(&config.cwd));
    let (ui_tx, mut ui_rx) = unbounded_channel();

    let session = session.map(|manager| Arc::new(StdMutex::new(manager)));
    let session_info = session.as_ref().map(|manager| {
        let manager = manager.lock().expect("session lock");
        (manager.path().to_path_buf(), manager.name())
    });
    let restored = messages.clone();
    let mut session_state = Session {
        provider,
        tools,
        system_prompt,
        cwd: config.cwd.clone(),
        context: Arc::new(Mutex::new(AgentContext { messages })),
        session: session.clone(),
        store: store.clone(),
        faces: faces.clone(),
        reflector: config.reflector,
        startup_planner: config.planner,
        eval_in_flight: Arc::new(AtomicBool::new(false)),
        ui_tx,
    };
    let initial_font = settings.font_size;
    let mut app = App::new(settings, config.cwd.clone(), Settings::default_path());
    // Announce before the first frame: another instance opening the same
    // session asks this one before it takes over.
    if let Some(session) = &session_state.session
        && let Err(error) = session.lock().expect("session lock").announce()
    {
        eprintln!("wind-pi: warning: could not announce the session: {error:#}");
    }
    app.set_resources(resources);
    app.set_memory(memory);
    app.mcp = mcp;
    app.components = components;
    let keybindings_path = Settings::default_path().with_file_name("keybindings.json");
    let (keys, warnings) = crate::keybindings::KeyBindings::load(&keybindings_path);
    app.set_keybindings(keys);
    for warning in warnings {
        app.push_notice(warning);
    }
    app.restore_transcript(&restored);
    for notice in notices {
        app.push_notice(notice);
    }
    if let Some((path, name)) = session_info {
        app.session_path = Some(path);
        app.session_name = name;
    }
    if app.settings.api_key.trim().is_empty() {
        app.open_settings();
        app.settings_field = 2;
        app.settings_error = Some("Set an API key to start. Enter saves, Esc closes.".to_string());
    }
    // Components are explicit now: only `/plusin load` registers a plugin.
    // The old directory watcher would violate that contract, so it is gone.
    let mut terminal = TerminalSession::new(initial_font)?;
    if let Some(warning) = terminal.font_warning() {
        app.push_notice(warning.to_string());
    }
    if let Some(warning) = terminal.input_warning() {
        app.push_notice(format!(
            "console input: {warning}; selecting text with the mouse can still capture keys"
        ));
    }

    let (key_tx, mut key_rx) = unbounded_channel();
    let gate = Arc::new(InputGate::default());
    let reader_gate = Arc::clone(&gate);
    std::thread::spawn(move || {
        loop {
            // Parked while a child process owns the terminal. Reading here
            // would race the child for every keystroke, so the loop only
            // checks `poll` — which consumes nothing — when it is not parked.
            if reader_gate.paused.load(Ordering::Acquire) {
                reader_gate.parked.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            reader_gate.parked.store(false, Ordering::Release);
            match event::poll(Duration::from_millis(100)) {
                Ok(true) => match event::read() {
                    Ok(key_event) => {
                        if key_tx.send(key_event).is_err() {
                            break;
                        }
                    }
                    // A read can fail while another process holds the input
                    // buffer or a resize lands mid-record. Retrying keeps the
                    // keyboard alive; giving up here is what turned one
                    // transient error into an interface that ignored every key.
                    Err(_) => {
                        if key_tx.is_closed() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                },
                Ok(false) => {}
                Err(_) => {
                    if key_tx.is_closed() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    });

    // Redraw only when something visible changed: drawing once per queued
    // event pays for a full transcript re-layout even when nothing on screen
    // moved.
    let mut redraw = true;
    let mut last_takeover = Instant::now();
    // The elapsed readout is the only thing that changes without an event.
    // Remembering the second it last showed lets the tick repaint once per
    // second instead of once per tick: the tick is a state check, not a frame.
    let mut shown_elapsed: Option<u64> = None;
    loop {
        if redraw {
            terminal.apply_font(app.settings.font_size)?;
            // Spend the request before drawing rather than after: a change made
            // while this frame is being built has to survive to the next pass,
            // not be cancelled by the frame it arrived during.
            app.take_paint();
            terminal.draw(&mut app)?;
            redraw = false;
        }
        tokio::select! {
            key_event = key_rx.recv() => {
                let Some(key_event) = key_event else { break };
                redraw = repaints(&key_event);
                match key_event {
                    Event::Key(key) => match app.handle_key(key) {
                        Action::None => {}
                        Action::Quit => break,
                        Action::Abort => app.abort(),
                        Action::Fork => {
                            fork_from(&mut app, &session_state, &sessions_dir, None).await;
                        }
                        Action::ForkAt(id) => {
                            fork_from(&mut app, &session_state, &sessions_dir, Some(id)).await;
                        }
                        Action::ListTools => {
                            let mut lines = vec!["Tools:".to_string()];
                            for name in session_state.tools.all_names() {
                                let mark = if session_state.tools.is_enabled(&name) {
                                    "on "
                                } else {
                                    "off"
                                };
                                lines.push(format!("  [{mark}] {name}"));
                            }
                            lines.push("  toggle with /tools on|off <names>".to_string());
                            if let Some(grants) = app.grants.summary() {
                                lines.push(format!("  approved this session: {grants}"));
                            }
                            app.push_notice(lines.join("\n"));
                        }
                        Action::ListInstances => {
                            match session_state.store.instances() {
                                Ok(rows) if rows.is_empty() => app.push_notice(
                                    "no other instance has written recently (the jsonl backend \n                                     cannot see them at all)"
                                        .to_string(),
                                ),
                                Ok(rows) => app.push_notice(render_instances(&rows)),
                                Err(error) => app.push_error(format!("{error:#}")),
                            }
                        }
                        Action::ShowPlan => {
                            let plan = session_state
                                .session
                                .as_ref()
                                .and_then(|session| session.lock().expect("session lock").plan());
                            match plan {
                                Some(plan) => app.push_notice(render_plan(&plan)),
                                None => app.push_notice(
                                    "no plan in this session; plans come from the recursive planner"
                                        .to_string(),
                                ),
                            }
                        }
                        Action::SetTools { enabled, names } => {
                            let mut changed = Vec::new();
                            let mut unknown = Vec::new();
                            for name in names {
                                if session_state.tools.set_enabled(&name, enabled) {
                                    changed.push(name);
                                } else {
                                    unknown.push(name);
                                }
                            }
                            if !changed.is_empty() {
                                app.push_notice(format!(
                                    "{} {}",
                                    if enabled { "enabled" } else { "disabled" },
                                    changed.join(", ")
                                ));
                            }
                            if !unknown.is_empty() {
                                app.push_error(format!("unknown tool(s): {}", unknown.join(", ")));
                            }
                        }
                        Action::ListComponents => {
                            let mut lines = vec!["WASM components:".to_string()];
                            if app.components.is_empty() {
                                lines.push(
                                    "  none loaded; put .wasm components in Component/ or pass --components"
                                        .to_string(),
                                );
                            }
                            for component in &app.components {
                                // The prompt-section flag matters at a glance: a
                                // component that injects text can change how the
                                // model behaves even before its tools are called.
                                let prompt = if component.prompt_section.is_some() {
                                    ", adds system prompt"
                                } else {
                                    ""
                                };
                                lines.push(format!(
                                    "  {}  ({} tool(s){})",
                                    component.id,
                                    component.tools.len(),
                                    prompt
                                ));
                                for tool in &component.tools {
                                    lines.push(format!(
                                        "      {:<32} risk {}",
                                        tool.name,
                                        tool.risk.as_str()
                                    ));
                                }
                            }
                            app.push_notice(lines.join("\n"));
                        }
                        Action::Plugin(spec) => {
                            if let Some((verb, arg)) = spec.split_once(' ') {
                                let result = match verb {
                                    "load" => plugins.load(arg.trim()).map(|names| {
                                        format!("loaded {} tool(s): {}", names.len(), names.join(", "))
                                    }),
                                    "unload" => plugins.unload(arg.trim()).map(|names| {
                                        format!("unloaded {} tool(s): {}", names.len(), names.join(", "))
                                    }),
                                    other => Err(anyhow::anyhow!("unknown /plusin verb: {other}")),
                                };
                                match result {
                                    Ok(message) => {
                                        app.components = plugins.list();
                                        rebuild_prompt(&mut app, &mut session_state, &config);
                                        app.push_notice(message);
                                    }
                                    Err(error) => app.push_error(format!("{error:#}")),
                                }
                            } else {
                                app.push_error("usage: /plusin load <dir> | /plusin unload <id|dir>".to_string());
                            }
                        }
                        Action::Remember(text) => {
                            match app.memory.remember(
                                &text,
                                Vec::new(),
                                "user",
                                wind_pi_feat::memory::MemoryScope::Project,
                            ) {
                                Ok(entry) => {
                                    rebuild_prompt(&mut app, &mut session_state, &config);
                                    app.push_notice(format!(
                                        "remembered [{}] {}",
                                        entry.id, entry.text
                                    ));
                                }
                                Err(error) => app.push_error(format!("memory: {error:#}")),
                            }
                        }
                        Action::MemorySetEnabled(on) => {
                            match app.memory.set_enabled(on) {
                                Ok(switch) => {
                                    if switch.changed {
                                        // The section is part of the system
                                        // prompt, so it has to be rebuilt: a
                                        // switch that only flipped a flag would
                                        // take effect one prompt too late.
                                        rebuild_prompt(&mut app, &mut session_state, &config);
                                    }
                                    let mut message =
                                        format!("memory {}", if on { "on" } else { "off" });
                                    if switch.read {
                                        message.push_str(&format!(
                                            "; {} fact(s) loaded",
                                            app.memory.entries().len()
                                        ));
                                    }
                                    if !switch.changed {
                                        message.push_str(" (no change)");
                                    }
                                    app.push_notice(message);
                                }
                                Err(error) => app.push_error(format!("memory: {error:#}")),
                            }
                            app.mark_dirty();
                        }
                        Action::MemoryEdit { id, text } => {
                            match app.memory.edit(&id, &text) {
                                Ok(None) => app.push_notice(format!("no memory entry {id}")),
                                Ok(Some(entry)) => {
                                    rebuild_prompt(&mut app, &mut session_state, &config);
                                    app.push_notice(format!("edited [{}] {}", entry.id, entry.text));
                                }
                                Err(error) => app.push_error(format!("memory: {error:#}")),
                            }
                        }
                        Action::MemoryAccept(id) => {
                            let result = if id == "all" {
                                app.memory.accept_all().map(|accepted| accepted.len())
                            } else {
                                app.memory
                                    .accept(&id)
                                    .map(|entry| usize::from(entry.is_some()))
                            };
                            match result {
                                Ok(0) => app.push_notice("nothing to accept"),
                                Ok(count) => {
                                    // The prompt is regenerated, not appended to:
                                    // a second accept must not stack a second
                                    // `<memory>` block.
                                    rebuild_prompt(&mut app, &mut session_state, &config);
                                    app.push_notice(format!("accepted {count} memory entr(y/ies)"));
                                }
                                Err(error) => app.push_error(format!("memory: {error:#}")),
                            }
                        }
                        Action::MemoryReject(id) => {
                            let rejected = if id == "all" {
                                let ids: Vec<String> = app
                                    .memory
                                    .pending()
                                    .iter()
                                    .map(|entry| entry.id.clone())
                                    .collect();
                                ids.into_iter()
                                    .filter(|id| app.memory.reject(id).unwrap_or(false))
                                    .count()
                            } else {
                                usize::from(app.memory.reject(&id).unwrap_or(false))
                            };
                            if rejected == 0 {
                                app.push_notice("nothing to reject");
                            } else {
                                app.push_notice(format!("rejected {rejected} candidate(s)"));
                            }
                            app.mark_dirty();
                        }
                        Action::MemoryForget(id) => {
                            match app.memory.forget(&id) {
                                Ok(false) => app.push_notice(format!("no memory entry {id}")),
                                Ok(true) => {
                                    rebuild_prompt(&mut app, &mut session_state, &config);
                                    app.push_notice(format!("forgot {id}"));
                                }
                                Err(error) => app.push_error(format!("memory: {error:#}")),
                            }
                        }
                        Action::MemoryEditFile { path, json } => {
                            let before = std::fs::read_to_string(&path).unwrap_or_default();
                            if let Err(error) = terminal.suspend() {
                                app.push_error(format!("could not release the terminal: {error}"));
                            } else {
                                gate.park();
                                let edited = editor::edit(&before);
                                gate.unpark();
                                while key_rx.try_recv().is_ok() {}
                                terminal.resume(app.settings.font_size)?;
                                redraw = true;
                                match edited {
                                    Ok(text) if text == before => {
                                        app.push_notice("no changes".to_string());
                                    }
                                    Ok(text) => {
                                        // An L1 edit is JSON: a broken brace would
                                        // silently drop the summary on the next
                                        // load, so it is refused before writing.
                                        if json
                                            && serde_json::from_str::<
                                                wind_pi_feat::memory::SessionMemory,
                                            >(&text)
                                            .is_err()
                                        {
                                            app.push_error(format!(
                                                "{}: not a valid session summary, nothing written",
                                                path.display()
                                            ));
                                        } else {
                                            match std::fs::write(&path, &text) {
                                                Ok(()) => app.push_notice(format!(
                                                    "wrote {}",
                                                    path.display()
                                                )),
                                                Err(error) => app.push_error(format!(
                                                    "could not write {}: {error}",
                                                    path.display()
                                                )),
                                            }
                                        }
                                    }
                                    Err(error) => app.push_error(error),
                                }
                            }
                        }
                        Action::RecallMemory(query) => {
                            app.recall_query = Some(query);
                            app.recall_inject = true;
                            rebuild_prompt(&mut app, &mut session_state, &config);
                            app.push_notice(
                                "recalled: the next request carries this session's summary \
                                 and the recent day summaries"
                                    .to_string(),
                            );
                        }
                        Action::MemoryEvalNow => {
                            if app.running {
                                app.push_error(
                                    "wait for the current task to finish, then /memory eval-now"
                                        .to_string(),
                                );
                            } else {
                                spawn_task_evaluation(&app, &session_state, true, true).await;
                                app.push_notice("memory evaluation requested".to_string());
                            }
                        }
                        Action::McpReload => {
                            let config_dir = Settings::default_path()
                                .parent()
                                .map(std::path::Path::to_path_buf)
                                .unwrap_or_else(|| PathBuf::from("."));
                            let loaded = wind_pi_host::mcp::load(&app.cwd, &config_dir, trusted).await;
                            session_state.tools.remove_prefix("mcp__");
                            let count = loaded.tools.len();
                            session_state.tools.extend(loaded.tools);
                            app.mcp = loaded.servers;
                            for warning in &loaded.warnings {
                                app.push_notice(format!("warning: {warning}"));
                            }
                            app.push_notice(format!(
                                "MCP reconnected: {} server(s), {count} tool(s)",
                                app.mcp.len()
                            ));
                        }
                        Action::TrustState => {
                            let store = wind_pi_base::trust::Trust::load();
                            let decision = match store.decision(&app.cwd) {
                                Some(true) => "trusted",
                                Some(false) => "denied",
                                None => "not decided",
                            };
                            let resources = wind_pi_base::trust::project_resources(&app.cwd).len();
                            app.push_notice(format!(
                                "project: {decision}; {resources} resource(s) found; /trust on|off to change"
                            ));
                        }
                        Action::ChangeDir(path) => {
                            let candidate = PathBuf::from(&path);
                            let target = if candidate.is_absolute() {
                                candidate
                            } else {
                                app.cwd.join(&candidate)
                            };
                            match std::fs::canonicalize(&target) {
                                Ok(dir) if dir.is_dir() => {
                                    app.cwd = dir.clone();
                                    session_state.cwd = dir.clone();
                                    let resources = wind_pi_feat::resources::Resources::load(
                                        &wind_pi_feat::resources::LoadOptions::from_config_at(
                                            &config, &dir, trusted,
                                        ),
                                    );
                                    app.set_resources(resources);
                                    // Project memory belongs to the directory,
                                    // so moving to another checkout loads that
                                    // checkout's facts — with the switch as it was.
                                    let memory_was_on = !app.memory.is_disabled();
                                    app.set_memory(reload_memory(&config, &dir, memory_was_on));
                                    let context_files = if config.no_context_files {
                                        Vec::new()
                                    } else {
                                        wind_pi_feat::prompt::load_context_files(&dir)
                                    };
                                    let mut prompt = config.system_prompt.clone().unwrap_or_else(|| {
                                        wind_pi_feat::prompt::build_system_prompt(
                                            &dir,
                                            &session_state.tools.specs(),
                                            &context_files,
                                        )
                                    });
                                    for extra in &config.append_system_prompt {
                                        prompt.push_str("\n\n");
                                        prompt.push_str(extra);
                                    }
                                    wind_pi_feat::context::append_system_sections(
                                        &mut prompt,
                                        &app.resources,
                                        &session_state.tools,
                                        &app.memory,
                                        app.settings.memory.budget_tokens(),
                                        app.recall_query.as_deref(),
                                        app.settings.context_budget(),
                                    );
                                    session_state.system_prompt = prompt;
                                    app.push_notice(format!(
                                        "working directory: {} (the session keeps its original folder)",
                                        dir.display()
                                    ));
                                }
                                _ => app.push_error(format!("not a directory: {path}")),
                            }
                        }
                        Action::OpenTree => {
                            if let Some(session) = &session_state.session {
                                let rows = session.lock().expect("session lock").tree_rows();
                                if rows.is_empty() {
                                    app.push_notice("the session has no entries yet");
                                } else {
                                    app.open_tree(rows);
                                }
                            } else {
                                app.push_notice("sessions are disabled (--no-session)");
                            }
                        }
                        Action::Reload => {
                            if let Err(error) = reload_environment(&config, &mut app, &mut session_state, trusted) {
                                app.push_error(error);
                            }
                        }
                        Action::SetTrust(enabled) => {
                            match wind_pi_base::trust::Trust::load().set(&app.cwd, enabled) {
                                Ok(()) => {
                                    trusted = enabled;
                                    app.push_notice(if enabled {
                                        "project trusted"
                                    } else {
                                        "project trust revoked"
                                    });
                                    if let Err(error) =
                                        reload_environment(&config, &mut app, &mut session_state, enabled)
                                    {
                                        app.push_error(error);
                                    }
                                }
                                Err(error) => app.push_error(format!("{error:#}")),
                            }
                        }
                        Action::Resume => {
                            match session_state.store.list(&config.cwd.to_string_lossy()) {
                                Ok(sessions) if sessions.is_empty() => {
                                    app.push_notice("no other sessions in this directory");
                                }
                                Ok(sessions) => app.open_resume_panel(sessions),
                                Err(error) => app.push_error(format!("{error:#}")),
                            }
                        }
                        Action::Submit { text, images } => {
                            // The prompt is built before any message exists, so
                            // the first submission is the first moment a task is
                            // known: recall the skills that match it, then run.
                            if session_state.context.lock().await.messages.is_empty() {
                                app.recall_query = Some(text.clone());
                                rebuild_prompt(&mut app, &mut session_state, &config);
                            }
                            session_state.spawn(&mut app, text, images)
                        }
                        Action::ExternalEditor => {
                            // The prompt is composed here and the editor runs
                            // outside the interface: suspend it first, park the
                            // input thread so the child gets the keystrokes,
                            // and take the text back into the input box rather
                            // than sending it, so Enter is still the only way
                            // a prompt leaves the interface.
                            let before = app.input.text();
                            if let Err(error) = terminal.suspend() {
                                app.push_error(format!("could not release the terminal: {error}"));
                            } else {
                                gate.park();
                                let edited = editor::edit(&before);
                                gate.unpark();
                                // Anything typed while the reader was parked and
                                // the editor did not consume is stale now.
                                while key_rx.try_recv().is_ok() {}
                                terminal.resume(app.settings.font_size)?;
                                redraw = true;
                                match edited {
                                    Ok(text) if text != before => {
                                        app.input.set_text(&text);
                                        app.refresh_completion();
                                        app.push_notice(format!(
                                            "edited prompt: {} line(s)",
                                            text.lines().count()
                                        ));
                                    }
                                    Ok(_) => {}
                                    Err(error) => app.push_error(error),
                                }
                            }
                        }
                        Action::SetName(name) => {
                            if let Some(session) = &session_state.session {
                                let result = session.lock().expect("session lock").set_name(&name);
                                match result {
                                    Ok(()) => app.session_name = Some(name),
                                    Err(error) => app.push_error(format!("{error:#}")),
                                }
                            } else {
                                app.push_notice("sessions are disabled (--no-session)");
                            }
                        }
                        Action::NewSession => {
                            // The session is ending, which is the moment memory
                            // is for: evaluate what is worth keeping before the
                            // transcript is dropped. Forced: the next session
                            // resets the cursor, so this is the last chance to
                            // read these messages.
                            spawn_task_evaluation(&app, &session_state, true, true).await;
                            if session_state.session.is_some() {
                                match SessionManager::create_with(
                                    session_state.store.clone(),
                                    &config.cwd,
                                    None,
                                ) {
                                    Ok(manager) => {
                                        let path = manager.path().to_path_buf();
                                        let name = manager.name();
                                        replace_session(&mut app, &session_state, manager);
                                        *session_state.context.lock().await = AgentContext::new();
                                        app.reset_transcript(Some(path), name);
                                    }
                                    Err(error) => app.push_error(format!("{error:#}")),
                                }
                            } else {
                                *session_state.context.lock().await = AgentContext::new();
                                app.reset_transcript(None, None);
                            }
                        }
                        Action::Compact => {
                            app.running = true;
                            app.run_started = Some(std::time::Instant::now());
                            let provider = session_state.provider.clone();
                            let model = app.settings.to_model();
                            let context = session_state.context.clone();
                            let session = session_state.session.clone();
                            let compaction = app.settings.compaction.clone();
                            let ui_tx = session_state.ui_tx.clone();
                            tokio::spawn(async move {
                                let mut guard = context.lock().await;
                                let result = wind_pi_base::compaction::compact_now(
                                    &*provider,
                                    &model,
                                    &mut guard.messages,
                                    session.as_deref(),
                                    &compaction,
                                )
                                .await;
                                let message = result
                                    .map(|outcome| {
                                        format!(
                                            "compacted {} -> {} messages",
                                            outcome.messages_before, outcome.messages_after
                                        )
                                    })
                                    .map_err(|error| format!("{error:#}"));
                                drop(guard);
                                // The older turns are gone, and with them the
                                // facts only they carried: the event loop runs
                                // one evaluation on the compacted transcript as
                                // soon as this lands.
                                let _ = ui_tx.send(UiEvent::CompactionDone(message));
                            });
                        }
                        Action::Shell(command) => {
                            app.running = true;
                            app.run_started = Some(std::time::Instant::now());
                            app.push_notice(format!("$ {command}"));
                            let tools = session_state.tools.clone();
                            let cwd = config.cwd.clone();
                            let context = session_state.context.clone();
                            let session = session_state.session.clone();
                            let ui_tx = session_state.ui_tx.clone();
                            tokio::spawn(async move {
                                let tool_context = wind_pi_base::tools::ToolContext::new(cwd);
                                let output = tools
                                    .execute(
                                        "bash",
                                        &serde_json::json!({ "command": command.clone() }),
                                        &tool_context,
                                    )
                                    .await;
                                let message = Message::User {
                                    content: format!("
        {}", output.text),
                                    images: Vec::new(),
                                    timestamp: now_millis(),
                                };
                                append_to_session(&session, &message, &ui_tx);
                                let mut guard = context.lock().await;
                                guard.messages.push(message);
                                drop(guard);
                                let result = if output.is_error {
                                    Err(output.text)
                                } else {
                                    Ok(output.text)
                                };
                                let _ = ui_tx.send(UiEvent::ShellDone(result));
                            });
                        }
                        Action::Export(path) => {
                            if let Some(session) = &session_state.session {
                                let destination = match path {
                                    Some(path) => std::path::PathBuf::from(path),
                                    None => {
                                        let id = session
                                            .lock()
                                            .expect("session lock")
                                            .header()
                                            .id
                                            .chars()
                                            .take(8)
                                            .collect::<String>();
                                        config
                                            .cwd
                                            .join(format!("wind-pi-session-{id}.jsonl"))
                                    }
                                };
                                let result = session
                                    .lock()
                                    .expect("session lock")
                                    .export_to(&destination);
                                match result {
                                    Ok(()) => app.push_notice(format!(
                                        "exported to {}",
                                        destination.display()
                                    )),
                                    Err(error) => app.push_error(format!("{error:#}")),
                                }
                            } else {
                                app.push_notice("sessions are disabled (--no-session)");
                            }
                        }
                        Action::Share => {
                            if let Some(session) = &session_state.session {
                                app.running = true;
                                app.run_started = Some(std::time::Instant::now());
                                let content = session
                                    .lock()
                                    .expect("session lock")
                                    .export_markdown();
                                let name = app
                                    .session_name
                                    .clone()
                                    .unwrap_or_else(|| "wind-pi session".to_string());
                                let ui_tx = session_state.ui_tx.clone();
                                tokio::spawn(async move {
                                    let result = wind_pi_feat::share::share_gist(&name, &content)
                                        .await
                                        .map_err(|error| format!("{error:#}"));
                                    let _ = ui_tx.send(UiEvent::ShareDone(result));
                                });
                            } else {
                                app.push_notice("sessions are disabled (--no-session)");
                            }
                        }
                        Action::Clone => {
                            if let Some(session) = &session_state.session {
                                let cloned = session
                                    .lock()
                                    .expect("session lock")
                                    .fork_to(session_state.store.clone(), &config.cwd);
                                match cloned {
                                    Ok(manager) => {
                                        let path = manager.path().to_path_buf();
                                        let name = manager.name();
                                        replace_session(&mut app, &session_state, manager);
                                        app.session_path = Some(path);
                                        app.session_name = name;
                                        app.push_notice("cloned the current session");
                                    }
                                    Err(error) => app.push_error(format!("{error:#}")),
                                }
                            } else {
                                app.push_notice("sessions are disabled (--no-session)");
                            }
                        }
                        Action::ResumeSession(path) => {
                            resume_session(&mut app, &mut session_state, &config, path).await;
                        }
                        Action::SessionList => {
                            // `/cd` moves the working directory without
                            // rewriting `config`, so the listing follows
                            // `session_state.cwd` to stay in the current tree.
                            match session_state.store.list(&session_state.cwd.to_string_lossy()) {
                                Ok(sessions) if sessions.is_empty() => {
                                    app.push_notice("no sessions in this directory yet");
                                }
                                Ok(sessions) => {
                                    let current = session_state
                                        .session
                                        .as_ref()
                                        .map(|session| {
                                            session.lock().expect("session lock").id().to_string()
                                        });
                                    app.push_notice(render_recent_sessions(&sessions, current.as_deref(), 10));
                                }
                                Err(error) => app.push_error(format!("{error:#}")),
                            }
                        }
                        Action::SessionContinue => {
                            if session_state.session.is_none() {
                                app.push_notice("sessions are disabled (--no-session)");
                            } else {
                                match session_state.store.list(&session_state.cwd.to_string_lossy()) {
                                    Ok(sessions) => {
                                        let current = session_state.session.as_ref().map(|session| {
                                            session.lock().expect("session lock").id().to_string()
                                        });
                                        match most_recent_other(&sessions, current.as_deref()) {
                                            Some(path) => {
                                                resume_session(
                                                    &mut app,
                                                    &mut session_state,
                                                    &config,
                                                    path,
                                                )
                                                .await;
                                            }
                                            None => app
                                                .push_notice("no other session to continue"),
                                        }
                                    }
                                    Err(error) => app.push_error(format!("{error:#}")),
                                }
                            }
                        }
                        Action::SessionSwitch(reference) => {
                            if session_state.session.is_none() {
                                app.push_notice("sessions are disabled (--no-session)");
                            } else {
                                match switch_target(
                                    session_state.store.as_ref(),
                                    &session_state.cwd.to_string_lossy(),
                                    &reference,
                                ) {
                                    Ok((id, path)) => {
                                        let current =
                                            session_state.session.as_ref().map(|session| {
                                                session
                                                    .lock()
                                                    .expect("session lock")
                                                    .id()
                                                    .to_string()
                                            });
                                        if current.as_deref() == Some(id.as_str()) {
                                            app.push_notice(format!("already in session {id}"));
                                        } else {
                                            resume_session(
                                                &mut app,
                                                &mut session_state,
                                                &config,
                                                path,
                                            )
                                            .await;
                                        }
                                    }
                                    Err(error) => app.push_error(error),
                                }
                            }
                        }
                        Action::Import(source) => {
                            let imported = SessionManager::open(std::path::Path::new(&source))
                                .and_then(|origin| {
                                    origin.fork_to(session_state.store.clone(), &config.cwd)
                                });
                            match imported {
                                Ok(manager) => {
                                    let path = manager.path().to_path_buf();
                                    let messages = manager.messages();
                                    let name = manager.name();
                                    let mut system_prompt =
                                        manager.system_prompt().unwrap_or_else(|| {
                                            let context_files =
                                                wind_pi_feat::prompt::load_context_files(&app.cwd);
                                            wind_pi_feat::prompt::build_system_prompt(
                                                &config.cwd,
                                                &session_state.tools.specs(),
                                                &context_files,
                                            )
                                        });
                                    wind_pi_feat::context::append_system_sections(
                                        &mut system_prompt,
                                        &app.resources,
                                        &session_state.tools,
                                        &app.memory,
                                        app.settings.memory.budget_tokens(),
                                        app.recall_query.as_deref(),
                                        app.settings.context_budget(),
                                    );
                                    if session_state.session.is_some() {
                                        replace_session(&mut app, &session_state, manager);
                                    }
                                    *session_state.context.lock().await = AgentContext {
                                        messages: messages.clone(),
                                    };
                                    session_state.system_prompt = system_prompt;
                                    app.restore_transcript(&messages);
                                    app.session_path = Some(path);
                                    app.session_name = name;
                                    app.push_notice(format!("imported {source}"));
                                }
                                Err(error) => app.push_error(format!("{error:#}")),
                            }
                        }
                        Action::Checkout(id) => {
                            if let Some(session) = &session_state.session {
                                let result =
                                    session.lock().expect("session lock").checkout(&id);
                                match result {
                                    Ok(()) => {
                                        let (messages, system_prompt) = {
                                            let guard =
                                                session.lock().expect("session lock");
                                            (guard.messages(), guard.system_prompt())
                                        };
                                        if let Some(prompt) = system_prompt {
                                            session_state.system_prompt = prompt;
                                        }
                                        *session_state.context.lock().await = AgentContext {
                                            messages: messages.clone(),
                                        };
                                        app.restore_transcript(&messages);
                                        app.push_notice(format!("checked out {id}"));
                                    }
                                    Err(error) => app.push_error(format!("{error:#}")),
                                }
                            } else {
                                app.push_notice("sessions are disabled (--no-session)");
                            }
                        }
                        Action::CheckoutWithSummary(id) => {
                            if let Some(session) = &session_state.session {
                                app.running = true;
                                app.run_started = Some(std::time::Instant::now());
                                let provider = session_state.provider.clone();
                                let model = app.settings.to_model();
                                let session = session.clone();
                                let context = session_state.context.clone();
                                let ui_tx = session_state.ui_tx.clone();
                                tokio::spawn(async move {
                                    let abandoned = session
                                        .lock()
                                        .expect("session lock")
                                        .abandoned_messages(&id);
                                    if abandoned.is_empty() {
                                        let _ = ui_tx.send(UiEvent::SessionRestored(Err(
                                            "nothing to summarize before that entry".to_string(),
                                        )));
                                        return;
                                    }
                                    let summary = wind_pi_base::compaction::summarize(
                                        &*provider, &model, &abandoned,
                                    )
                                    .await;
                                    let result = match summary {
                                        Ok(summary) => {
                                            let result = {
                                                let mut guard = session
                                                    .lock()
                                                    .expect("session lock");
                                                guard.checkout(&id).and_then(|
                                                    _
                                                | guard.apply_branch_summary(&summary))
                                            };
                                            match result {
                                                Ok(()) => {
                                                    let (messages, name) = {
                                                        let guard = session
                                                            .lock()
                                                            .expect("session lock");
                                                        (guard.messages(), guard.name())
                                                    };
                                                    *context.lock().await = AgentContext {
                                                        messages: messages.clone(),
                                                    };
                                                    Ok(RestoredSession {
                                                        messages,
                                                        name,
                                                        notice: format!(
                                                            "checked out {id} with a branch summary"
                                                        ),
                                                    })
                                                }
                                                Err(error) => Err(format!("{error:#}")),
                                            }
                                        }
                                        Err(error) => Err(format!("{error:#}")),
                                    };
                                    let _ = ui_tx.send(UiEvent::SessionRestored(result));
                                });
                            } else {
                                app.push_notice("sessions are disabled (--no-session)");
                            }
                        }
                        Action::DeleteSession(path) => {
                            let deleted = session_state
                                .store
                                .delete(&path.to_string_lossy().to_string());
                            match deleted {
                                Ok(()) => {
                                    match session_state.store.list(&session_state.cwd.to_string_lossy()) {
                                        Ok(sessions) => {
                                            app.refresh_resume(sessions);
                                            app.push_notice(format!(
                                                "deleted {}",
                                                path.display()
                                            ));
                                        }
                                        Err(error) => {
                                            app.push_error(format!("{error:#}"));
                                        }
                                    }
                                }
                                Err(error) => app.push_error(format!(
                                    "could not delete {}: {error}",
                                    path.display()
                                )),
                            }
                        }
                        Action::RenameSession { path, name } => {
                            let result = SessionManager::open_with(
                                session_state.store.clone(),
                                &path.to_string_lossy(),
                            )
                            .and_then(|mut manager| manager.set_name(&name));
                            match result {
                                Ok(()) => {
                                    match session_state.store.list(&session_state.cwd.to_string_lossy()) {
                                        Ok(sessions) => {
                                            app.refresh_resume(sessions);
                                            app.push_notice(format!("renamed to {name}"));
                                        }
                                        Err(error) => {
                                            app.push_error(format!("{error:#}"));
                                        }
                                    }
                                }
                                Err(error) => app.push_error(format!("{error:#}")),
                            }
                        }
                    },
                    Event::Paste(text) => app.handle_paste(&text),
                    Event::Resize(_, _) => {}
                    _ => {}
                }
            }
            ui_event = ui_rx.recv() => {
                // Agent events do not repaint on their own. They mark the screen
                // dirty and the tick below spends that request, so a model that
                // streams a thousand deltas a second costs ten frames, not a
                // thousand full transcript re-layouts.
                if let Some(ui_event) = ui_event {
                    // The successful end of a prompt is the "task finished"
                    // boundary. Evaluate memory here, where settings, the
                    // store and the current session are all in scope. A turn
                    // that still has tool calls coming is a mid-run boundary:
                    // `eval_mode = turn` evaluates there, `task` waits.
                    match &ui_event {
                        UiEvent::PromptDone(Ok(())) => {
                            spawn_task_evaluation(&app, &session_state, false, true).await;
                        }
                        // Compaction drops the older turns, so it is also a
                        // boundary: evaluate the compacted transcript now, while
                        // the facts are still in it. Forced, because the turns
                        // the window would have carried are about to be
                        // replaced by the summary.
                        UiEvent::CompactionDone(Ok(_)) => {
                            spawn_task_evaluation(&app, &session_state, true, true).await;
                        }
                        UiEvent::AssistantMessage {
                            has_tool_calls: true,
                            ..
                        } if wind_pi_feat::memory::eval::EvalMode::parse(
                            &app.settings.memory.eval_mode,
                        ) == wind_pi_feat::memory::eval::EvalMode::Turn =>
                        {
                            spawn_task_evaluation(&app, &session_state, false, false).await;
                        }
                        _ => {}
                    }
                    app.handle_ui_event(ui_event);
                }
            }
            // The tick is a state check, not a frame: it repairs the console
            // input mode and moves the elapsed readout on, and it only pays
            // for a repaint when one of those two actually changed something.
            // Deriving the repaint from `app.running` instead made the prompt
            // box repaint ten times a second for the whole turn, which moved
            // the terminal cursor and reset its blink at the same rate.
            _ = tokio::time::sleep(Duration::from_millis(100)) => {
                // The console input mode is window state shared with every
                // other process attached to it, and a mode that puts echo,
                // line input, mouse reporting or quick-edit back makes the
                // keyboard look dead. Repairing it on the tick means the next
                // keystroke lands instead of being swallowed.
                terminal.assert_input_mode();
                let elapsed = app.running.then(|| app.elapsed_seconds());
                let ticked = elapsed != shown_elapsed;
                shown_elapsed = elapsed;
                redraw = redraw || app.take_paint() || ticked;
                if last_takeover.elapsed() >= Duration::from_secs(5) {
                    last_takeover = Instant::now();
                    answer_pending_takeover(&mut app, &session_state);
                }
            }
        }
        if app.should_quit {
            break;
        }
    }
    if let Some(session) = &session_state.session {
        let _ = session.lock().expect("session lock").release();
    }
    Ok(())
}

/// Answers a takeover request from another instance.
///
/// Accepting only withdraws this instance's announcement: the session stays
/// loaded here, and a later edit forks it through the version check, so the
/// other instance continues without either side losing work.
fn answer_pending_takeover(app: &mut App, session_state: &Session) {
    let Some(session) = &session_state.session else {
        return;
    };
    let pending = session.lock().expect("session lock").pending_takeover();
    match pending {
        Ok(Some(request)) => {
            let answered = session
                .lock()
                .expect("session lock")
                .answer_takeover(&request, true);
            match answered {
                Ok(()) => app.push_notice(format!(
                    "instance {} asked for this session; it may take over (a later edit here forks)",
                    request.requester
                )),
                Err(error) => {
                    app.push_error(format!("could not answer the takeover request: {error:#}"))
                }
            }
        }
        Ok(None) => {}
        Err(error) => app.push_error(format!("could not check for takeover requests: {error:#}")),
    }
}

/// Owns the terminal and restores it on drop, including on errors and panics.
struct TerminalSession {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    #[cfg(windows)]
    _utf8: Utf8Console,
    /// Repairs the console input mode while the TUI owns the console, and
    /// restores the mode captured on entry once `Drop` has run.
    #[cfg(windows)]
    console: Option<ConsoleInputGuard>,
    font_size: Option<u16>,
    font_warning: Option<&'static str>,
    /// Why the console input mode could not be claimed, if it could not.
    input_warning: Option<&'static str>,
    #[cfg(windows)]
    original_font: Option<CONSOLE_FONT_INFOEX>,
}

impl TerminalSession {
    fn new(font_size: Option<u16>) -> Result<Self> {
        install_panic_hook();
        #[cfg(windows)]
        let utf8 = Utf8Console::enable();
        // Captured before raw mode so restoring it also undoes raw mode's
        // keyboard flags.
        #[cfg(windows)]
        let mut input_warning = None;
        #[cfg(windows)]
        let console = match ConsoleInputGuard::disable() {
            Ok(guard) => Some(guard),
            Err(reason) => {
                input_warning = Some(reason);
                None
            }
        };
        #[cfg(not(windows))]
        let input_warning: Option<&'static str> = None;
        enable_raw_mode().context("failed to enable raw mode")?;
        TUI_ACTIVE.store(true, Ordering::Relaxed);
        let mut stdout = io::stdout();
        if let Err(error) = execute!(stdout, EnterAlternateScreen, EnableBracketedPaste) {
            TUI_ACTIVE.store(false, Ordering::Relaxed);
            let _ = disable_raw_mode();
            return Err(error).context("failed to enter the alternate screen");
        }
        // Any earlier build could have left the terminal reporting the mouse;
        // that state survives the process, so it is cleared on entry too.
        let _ = stdout.write_all(REPORTING_OFF.as_bytes());
        let _ = stdout.flush();
        let terminal = Terminal::new(CrosstermBackend::new(stdout))
            .context("failed to create the terminal")?;
        let mut session = Self {
            terminal,
            #[cfg(windows)]
            _utf8: utf8,
            #[cfg(windows)]
            console,
            font_size: None,
            font_warning: None,
            input_warning,
            #[cfg(windows)]
            original_font: None,
        };
        session.apply_font(font_size)?;
        Ok(session)
    }

    fn font_warning(&self) -> Option<&'static str> {
        self.font_warning
    }

    fn input_warning(&self) -> Option<&'static str> {
        self.input_warning
    }

    /// Puts the console back into the mode the interface needs when something
    /// else attached to the window changed it.
    ///
    /// Without this, a stale writer that turns quick-edit or echo back on
    /// leaves a running interface whose every keystroke is eaten by the
    /// console, with nothing in the program able to notice.
    fn assert_input_mode(&mut self) {
        #[cfg(windows)]
        if let Some(console) = self.console.as_mut() {
            console.assert_clean();
        }
    }

    fn apply_font(&mut self, size: Option<u16>) -> Result<()> {
        if self.font_size == size {
            return Ok(());
        }
        #[cfg(windows)]
        {
            if let Some(size) = size {
                if std::env::var_os("WT_SESSION").is_some() {
                    self.font_warning = Some(
                        "font size is managed by Windows Terminal (Ctrl+Plus/Minus or Settings)",
                    );
                } else if self.set_console_font(size) {
                    self.font_warning = None;
                } else {
                    self.font_warning = Some("this terminal does not allow changing the font size");
                }
            } else if self.restore_console_font() {
                self.font_warning = None;
            }
        }
        self.font_size = size;
        Ok(())
    }

    #[cfg(windows)]
    fn set_console_font(&mut self, size: u16) -> bool {
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle.is_null() {
                return false;
            }
            if self.original_font.is_none() {
                let mut current = CONSOLE_FONT_INFOEX {
                    cbSize: std::mem::size_of::<CONSOLE_FONT_INFOEX>() as u32,
                    ..Default::default()
                };
                if GetCurrentConsoleFontEx(handle, 0, &mut current) != 0 {
                    self.original_font = Some(current);
                }
            }
            let mut info = self.original_font.unwrap_or_default();
            info.cbSize = std::mem::size_of::<CONSOLE_FONT_INFOEX>() as u32;
            info.dwFontSize = COORD {
                X: 0,
                Y: size as i16,
            };
            SetCurrentConsoleFontEx(handle, 0, &info) != 0
        }
    }

    #[cfg(windows)]
    fn restore_console_font(&mut self) -> bool {
        unsafe {
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle.is_null() {
                return false;
            }
            let Some(info) = self.original_font.take() else {
                return true;
            };
            SetCurrentConsoleFontEx(handle, 0, &info) != 0
        }
    }

    fn draw(&mut self, app: &mut App) -> Result<()> {
        self.terminal
            .draw(|frame| ui::render(frame, app))
            .context("failed to draw the interface")?;
        Ok(())
    }

    /// Gives the terminal back to the shell for a child process.
    ///
    /// Raw mode, the alternate screen and bracketed paste are all process
    /// state that a console editor would misbehave under, and the console input
    /// mode on Windows is shared with the child: an editor launched with echo
    /// and line input turned off looks broken. The guard is dropped (restoring
    /// the mode captured on entry) and rebuilt on resume.
    fn suspend(&mut self) -> Result<()> {
        #[cfg(windows)]
        {
            self.console = None;
        }
        disable_raw_mode().context("failed to leave raw mode")?;
        execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            LeaveAlternateScreen
        )
        .context("failed to leave the alternate screen")?;
        let _ = self.terminal.show_cursor();
        Ok(())
    }

    /// Takes the terminal back after `suspend`.
    ///
    /// The alternate screen comes back empty, so the interface repaints from
    /// its own state rather than trying to keep what the shell scrolled.
    fn resume(&mut self, font_size: Option<u16>) -> Result<()> {
        #[cfg(windows)]
        match ConsoleInputGuard::disable() {
            Ok(guard) => {
                self.console = Some(guard);
                self.input_warning = None;
            }
            Err(reason) => self.input_warning = Some(reason),
        }
        enable_raw_mode().context("failed to re-enter raw mode")?;
        execute!(
            self.terminal.backend_mut(),
            EnterAlternateScreen,
            EnableBracketedPaste
        )
        .context("failed to re-enter the alternate screen")?;
        let _ = self
            .terminal
            .backend_mut()
            .write_all(REPORTING_OFF.as_bytes());
        self.terminal
            .clear()
            .context("failed to clear the screen")?;
        // `apply_font` skips work when the size did not change, and the console
        // it just reclaimed has whatever font the editor left behind.
        self.font_size = None;
        self.apply_font(font_size)?;
        Ok(())
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            let _ = self.restore_console_font();
        }
        let _ = disable_raw_mode();
        TUI_ACTIVE.store(false, Ordering::Relaxed);
        let _ = self
            .terminal
            .backend_mut()
            .write_all(TERMINAL_RESET.as_bytes());
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            LeaveAlternateScreen
        );
        let _ = self.terminal.show_cursor();
    }
}

/// Set while a `TerminalSession` owns the terminal, so the panic hook knows
/// whether a panic is about to leave the terminal in a mode this process set.
static TUI_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Undoes the reporting modes on panic as well as on exit.
///
/// A panic on the main thread unwinds through `Drop`, but a panic anywhere else
/// (a task, a tool) leaves the process alive with the terminal still reporting
/// focus and bracketed paste. Those modes live in the terminal, not the
/// process, so the next program inherits them: a shell receives `?2004` markers
/// around every paste, and a client that does not strip them inserts escape
/// debris into its prompt. The hook only resets modes, never the screen, so a
/// caught panic does not destroy the interface that is still running.
fn install_panic_hook() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if TUI_ACTIVE.load(Ordering::Relaxed) {
                let mut stdout = io::stdout();
                let _ = stdout.write_all(TERMINAL_RESET.as_bytes());
                let _ = stdout.flush();
            }
            previous(info);
        }));
    });
}

/// Turns off every reporting mode this interface could have inherited: `?1000`
/// press, `?1002` drag, `?1003` any motion, `?1006` SGR encoding, `?1015` urxvt
/// encoding, `?1004` focus.
///
/// The interface has no pointer handling at all, but the reporting state lives
/// in the terminal and survives the process. A build that enabled it and exited
/// without undoing it (panic, killed window) leaves the next run flooded with
/// pointer events, and a click then starts a terminal-side selection that eats
/// keystrokes. So the disables are written on entry as well as on exit.
const REPORTING_OFF: &str = "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1015l\x1b[?1004l";

/// Everything the interface turns on, turned off again.
///
/// `?2004` (bracketed paste) is enabled on entry, so it belongs to the exit
/// path and to the panic hook, but not to `REPORTING_OFF`: undoing it on entry
/// would disable the paste mode that is set right afterwards.
const TERMINAL_RESET: &str =
    "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1015l\x1b[?1004l\x1b[?2004l";

/// Lets the interface hand the terminal to a child process.
///
/// The input thread is a plain `std::thread` blocked in crossterm, so it cannot
/// be paused from outside. Instead it checks `paused` between polls and records
/// that it is parked, and the caller waits for that record before starting the
/// child. Without the handshake a keystroke intended for the editor could still
/// be read by the interface first, and the child would come up one key short.
#[derive(Default)]
struct InputGate {
    paused: AtomicBool,
    parked: AtomicBool,
}

impl InputGate {
    /// Stops the input thread from reading and waits until it says so.
    fn park(&self) {
        self.paused.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_millis(500);
        while !self.parked.load(Ordering::Acquire) {
            if Instant::now() >= deadline {
                // The thread may be inside a poll that is about to return; a
                // missed handshake is not worth refusing to open the editor.
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets the input thread read again.
    fn unpark(&self) {
        self.parked.store(false, Ordering::Release);
        self.paused.store(false, Ordering::Release);
    }
}

/// Whether an input event can change what is on screen.
///
/// Mouse, focus, and key-release reports repaint nothing here: the pointer is
/// not used, and repainting per report is what turned a stale mouse-reporting
/// mode into a client that ignored keys.
fn repaints(event: &Event) -> bool {
    match event {
        Event::Key(key) => key.kind != KeyEventKind::Release,
        Event::Paste(_) | Event::Resize(_, _) => true,
        _ => false,
    }
}

/// The console input bits the interface must keep clear while it owns the
/// console.
///
/// `ENABLE_MOUSE_INPUT` hands pointer records to the process, and
/// `ENABLE_QUICK_EDIT_MODE` makes a click start a text selection that swallows
/// every keystroke until Esc. The three raw-mode bits are here for the same
/// reason: a process that restores echo or line input makes the console buffer
/// keystrokes until Enter, which looks exactly like a dead keyboard.
///
/// `ENABLE_VIRTUAL_TERMINAL_INPUT` is the other way to break the keyboard.
/// With it on, conhost translates PageUp into `ESC [ 5 ~` KEY_EVENTs instead
/// of one `VK_PRIOR` event, so crossterm reports Esc followed by three plain
/// characters: Esc clears the prompt (`Interrupt`) and `[5~` lands in the
/// input box. The mode belongs to the window, so a child process (PowerShell
/// in particular) can switch it on mid-run; the 100ms check below puts it back.
#[cfg(windows)]
const CONSOLE_BITS_OFF: u32 = ENABLE_ECHO_INPUT
    | ENABLE_LINE_INPUT
    | ENABLE_PROCESSED_INPUT
    | ENABLE_MOUSE_INPUT
    | ENABLE_QUICK_EDIT_MODE
    | ENABLE_VIRTUAL_TERMINAL_INPUT;

/// The mode the interface wants: everything as it is, minus `CONSOLE_BITS_OFF`.
///
/// `ENABLE_EXTENDED_FLAGS` is required for the quick-edit bit to take effect.
/// `ENABLE_WINDOW_INPUT` stays as it is: crossterm relies on it to deliver the
/// resize events that trigger a redraw.
#[cfg(windows)]
fn tui_console_mode(mode: u32) -> u32 {
    (mode | ENABLE_EXTENDED_FLAGS) & !CONSOLE_BITS_OFF
}

/// Keeps the console out of quick-edit, echo, mouse-reporting, and VT-input
/// mode while the TUI owns it, and restores the mode captured on entry when it
/// drops (with VT input left off; see [`restored_console_mode`]).
///
/// Two things make this fragile enough to need a guard object rather than a
/// one-shot call. The mode is window state shared by every process attached to
/// the console, so any of them can change it behind the interface's back; and
/// `GetStdHandle(STD_INPUT_HANDLE)` is not always the console — when stdin is
/// redirected it is a pipe, `GetConsoleMode` fails, and the change is skipped
/// while crossterm keeps driving the real console through `CONIN$`. The device
/// is therefore opened by name, exactly as crossterm does, and the standard
/// handle is only a fallback.
#[cfg(windows)]
struct ConsoleInputGuard {
    /// `CONIN$`, when it could be opened. Holding the file keeps `handle` valid
    /// for the lifetime of the guard; `None` means the standard input handle
    /// was used instead.
    _device: Option<std::fs::File>,
    handle: HANDLE,
    original: u32,
}

#[cfg(windows)]
impl ConsoleInputGuard {
    fn disable() -> Result<Self, &'static str> {
        use std::os::windows::io::AsRawHandle;

        let device = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONIN$")
            .ok();
        let handle = match &device {
            Some(file) => file.as_raw_handle() as HANDLE,
            // SAFETY: `GetStdHandle` only reads process state.
            None => unsafe { GetStdHandle(STD_INPUT_HANDLE) },
        };
        if handle.is_null() {
            return Err("the console has no input handle");
        }
        let mut original = 0u32;
        // SAFETY: `handle` is a live console handle for the whole call.
        if unsafe { GetConsoleMode(handle, &mut original) } == 0 {
            return Err("the console refused to report its input mode");
        }
        let wanted = tui_console_mode(original);
        // SAFETY: see above.
        if unsafe { SetConsoleMode(handle, wanted) } == 0 {
            return Err("the console refused to leave quick-edit mode");
        }
        Ok(Self {
            _device: device,
            handle,
            original,
        })
    }

    /// Re-applies the mode when something else attached to the console put
    /// echo, line input, mouse reporting, quick-edit or VT input back.
    fn assert_clean(&mut self) {
        let mut mode = 0u32;
        // SAFETY: `handle` is valid for as long as the guard is alive.
        if unsafe { GetConsoleMode(self.handle, &mut mode) } == 0 {
            return;
        }
        if mode & CONSOLE_BITS_OFF == 0 {
            return;
        }
        // SAFETY: see above.
        let _ = unsafe { SetConsoleMode(self.handle, tui_console_mode(mode)) };
    }
}

/// The mode to hand back when the interface releases the console.
///
/// `original` can contain VT input when a child switched it on while the guard
/// was dropped for `suspend()` and `resume()` captured the mode afterwards.
/// That bit is never handed back: it makes every special key arrive as
/// escape-sequence characters in the next client attached to this console.
#[cfg(windows)]
fn restored_console_mode(original: u32) -> u32 {
    original & !ENABLE_VIRTUAL_TERMINAL_INPUT
}

#[cfg(windows)]
impl Drop for ConsoleInputGuard {
    fn drop(&mut self) {
        // SAFETY: `handle` is still valid here — `device` is dropped after this
        // method returns — and `original` came from `GetConsoleMode`.
        let _ = unsafe { SetConsoleMode(self.handle, restored_console_mode(self.original)) };
    }
}

/// Switches the console to UTF-8 while the TUI owns it and restores the
/// previous code page on drop.
///
/// Consoles on a 936/GBK code page (the Windows default for Chinese locales)
/// interpret UTF-8 bytes as GBK, so box drawing and CJK text arrive as mojibake
/// and every width calculation drifts. crossterm writes UTF-8 bytes to the
/// console and does not change the code page itself.
#[cfg(windows)]
struct Utf8Console {
    input: u32,
    output: u32,
}

#[cfg(windows)]
impl Utf8Console {
    fn enable() -> Self {
        // SAFETY: console code page calls are process-global and have no
        // memory-safety requirements.
        unsafe {
            let input = GetConsoleCP();
            let output = GetConsoleOutputCP();
            SetConsoleCP(65001);
            SetConsoleOutputCP(65001);
            Self { input, output }
        }
    }
}

#[cfg(windows)]
impl Drop for Utf8Console {
    fn drop(&mut self) {
        // SAFETY: see `enable`.
        unsafe {
            SetConsoleCP(self.input);
            SetConsoleOutputCP(self.output);
        }
    }
}

/// Loads the memory store for `cwd`, honouring `--no-memory` and the setting.
fn load_memory(config: &Config, cwd: &std::path::Path) -> wind_pi_feat::memory::Memory {
    wind_pi_feat::memory::Memory::for_run(
        wind_pi_feat::memory::MemoryPaths::for_cwd(cwd),
        config.memory,
        config.no_memory,
    )
}

/// Reloads the store for `cwd`, keeping the on/off switch where it was.
///
/// `/cd` and `/reload` replace the store, so without this an off store would
/// come back on.
fn reload_memory(
    config: &Config,
    cwd: &std::path::Path,
    was_on: bool,
) -> wind_pi_feat::memory::Memory {
    let mut memory = load_memory(config, cwd);
    if was_on && memory.set_enabled(true).is_err() {
        // `--no-memory` wins over the switch; the store stays blocked.
    }
    memory
}


/// Regenerates the session's system prompt after something it is built from
/// changed (an accepted memory, a forgotten one, a remembered fact).
///
/// Regenerating rather than appending is what keeps the sections from stacking:
/// accepting two candidates must not inject `<memory>` twice, and it keeps the
/// base text in step with a `/cd`.
fn rebuild_prompt(app: &mut App, session_state: &mut Session, config: &Config) {
    let context_files = if config.no_context_files {
        Vec::new()
    } else {
        wind_pi_feat::prompt::load_context_files(&app.cwd)
    };
    let mut prompt = config.system_prompt.clone().unwrap_or_else(|| {
        wind_pi_feat::prompt::build_system_prompt(
            &app.cwd,
            &session_state.tools.specs(),
            &context_files,
        )
    });
    for extra in &config.append_system_prompt {
        prompt.push_str("\n\n");
        prompt.push_str(extra);
    }
    let layer_paths = wind_pi_feat::memory::MemoryPaths::for_cwd(&app.cwd);
    let session_id = app
        .session_path
        .as_ref()
        .and_then(|path| path.file_stem())
        .and_then(|stem| stem.to_str())
        .unwrap_or("unsaved");
    let session_section = wind_pi_feat::memory::store::read_session(&layer_paths, session_id)
        .map(|summary| {
            (
                wind_pi_feat::memory::store::render_session_summary(&summary),
                app.settings.memory.session_tokens,
            )
        });
    let daily_section = if daily_is_injected(app) {
        daily_section(app, &layer_paths, now_seconds())
    } else {
        None
    };
    wind_pi_feat::context::append_system_sections_with_layers(
        &mut prompt,
        wind_pi_feat::context::SystemSections {
            resources: &app.resources,
            tools: &session_state.tools,
            memory: &app.memory,
            memory_budget: app.settings.memory.budget_tokens(),
            query: app.recall_query.as_deref(),
            context_tokens: app.settings.context_budget(),
            layers: wind_pi_feat::context::LayerSections {
                session: session_section,
                daily: daily_section,
            },
        },
    );
    session_state.system_prompt = prompt;
    // The recalled sections are baked into the prompt now; the door closes
    // again so ordinary turns do not pay for them.
    app.recall_inject = false;
}

/// Whether this prompt carries the L2 day summaries.
///
/// L2 is recall-only: an ordinary turn does not pay for a daily summary, and
/// `memory-inject-daily` is the kill switch for the recall itself.
fn daily_is_injected(app: &App) -> bool {
    app.settings.memory.inject_daily && app.recall_inject
}

/// Releases the one-evaluation-at-a-time claim when the evaluation ends,
/// including on the early returns inside the spawned task.
struct EvalSlot(Arc<AtomicBool>);

impl Drop for EvalSlot {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Evaluates one finished task into L1/L2/L3 in the background.
///
/// Only runs when the layered memory settings are on. Failures are reported as
/// notices; they never touch the prompt result, which has already been handed
/// to the user. `is_end` separates the two triggers: a run that ended, and a
/// turn inside a run that is still going (`eval_mode = turn`).
async fn spawn_task_evaluation(app: &App, session_state: &Session, force: bool, is_end: bool) {
    if app.memory.is_disabled() {
        return;
    }
    let settings = app.settings.memory.clone();
    let mode = wind_pi_feat::memory::eval::EvalMode::parse(&settings.eval_mode);
    if mode == wind_pi_feat::memory::eval::EvalMode::Off && !force {
        return;
    }
    // One evaluation at a time. `compare_exchange` makes the check and the
    // claim one step, so two turns finishing together cannot both start one.
    if session_state
        .eval_in_flight
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let paths = wind_pi_feat::memory::MemoryPaths::for_cwd(&app.cwd);
    let provider = session_state.provider.clone();
    let model = app.settings.to_model();
    let ui_tx = session_state.ui_tx.clone();
    let session_id = app
        .session_path
        .as_ref()
        .and_then(|path| path.file_stem())
        .and_then(|stem| stem.to_str())
        .unwrap_or("unsaved")
        .to_string();
    let messages = session_state.context.lock().await.messages.clone();
    if messages.is_empty() {
        if force {
            let _ = ui_tx.send(UiEvent::Notice(
                "nothing to evaluate: this session has no messages yet".to_string(),
            ));
        }
        return;
    }
    let budget = app.settings.context_budget() / 8;
    let slot = EvalSlot(session_state.eval_in_flight.clone());
    let write_layers = settings.auto_write_session_daily;

    tokio::spawn(async move {
        // Held for the whole evaluation; dropping it frees the next one.
        let _slot = slot;
        let mut cursor = wind_pi_feat::memory::store::read_cursor(&paths);
        // Only the messages the last evaluation did not see: a task that ends
        // twice in a row must not pay for the same transcript twice.
        let fresh = wind_pi_feat::memory::eval::new_messages(&cursor, &session_id, &messages);
        // The turn number is per session; a cursor left by another session
        // must not keep counting.
        let turn = if cursor.last_session_id == session_id {
            cursor.last_turn + 1
        } else {
            1
        };
        let user_turns = wind_pi_feat::memory::eval::count_user_turns(&messages);
        if !force && fresh.is_empty() {
            return;
        }
        if !force
            && !wind_pi_feat::memory::eval::should_evaluate(
                mode,
                is_end,
                user_turns,
                settings.eval_every_turns,
            )
        {
            return;
        }
        let session = wind_pi_feat::memory::store::read_session(&paths, &session_id);
        let daily = wind_pi_feat::memory::store::read_day(&paths, &local_day());
        let known: Vec<String> = wind_pi_feat::memory::store::read_jsonl::<
            wind_pi_feat::memory::MemoryEntry,
        >(&paths.project.join("long-term.jsonl"))
        .into_iter()
        .take(50)
        .map(|entry| format!("[{}] {} ({})", entry.id, entry.text, entry.kind.as_str()))
        .collect();
        let prompt = wind_pi_feat::memory::eval::build_prompt(
            fresh,
            session.as_ref(),
            Some(&daily),
            &known,
            8,
            budget,
        );
        let result = wind_pi_feat::memory::eval::evaluate(
            &*provider,
            &model,
            &prompt,
            8,
        )
        .await;
        match result {
            Ok(evaluation) => {
                match wind_pi_feat::memory::eval::apply(
                    &paths,
                    &evaluation,
                    &mut cursor,
                    &session_id,
                    turn,
                    messages.len(),
                    write_layers,
                ) {
                    Ok(outcome) if outcome.staged > 0 => {
                        let _ = ui_tx.send(UiEvent::Notice(format!(
                            "{} memory candidate(s) staged for review: /memory pending",
                            outcome.staged
                        )));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        // The cursor did not advance, so the next boundary
                        // retries the same messages; recording it makes the
                        // retry visible in `/memory stats` instead of silent.
                        let _ = wind_pi_feat::memory::store::record_retry(
                            &paths,
                            &session_id,
                            &format!("{error:#}"),
                        );
                        let _ = ui_tx.send(UiEvent::Notice(format!("memory evaluation failed: {error:#}")));
                    }
                }
            }
            Err(error) => {
                let _ = wind_pi_feat::memory::store::record_retry(
                    &paths,
                    &session_id,
                    &format!("{error:#}"),
                );
                let _ = ui_tx.send(UiEvent::Notice(format!("memory evaluation failed: {error:#}")));
            }
        }
    });
}

/// Today's date as `YYYY-MM-DD`, the same key the store names day files after.
fn local_day() -> String {
    wind_pi_feat::memory::store::today()
}

/// Seconds since the epoch, for the day-file walk below.
fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// The L2 section for a recall: the newest `days_to_inject` day files that have
/// something in them.
///
/// Zero means "carry no day summaries at all" — the earlier `.max(1)` made the
/// setting impossible to turn off short of `memory-inject-daily`. The cap only
/// stops a mistyped value from walking every file ever written.
fn daily_section(
    app: &App,
    paths: &wind_pi_feat::memory::MemoryPaths,
    now: i64,
) -> Option<(String, usize)> {
    let days: Vec<_> = (0..app.settings.memory.days_to_inject.min(365))
        .filter_map(|offset| {
            // Convert with the same civil-date helper the evaluator uses.
            let day = wind_pi_feat::memory::store::civil_date(now - offset as i64 * 86_400);
            let memory = wind_pi_feat::memory::store::read_day(paths, &day);
            (!memory.highlights.is_empty()
                || !memory.decisions.is_empty()
                || !memory.carried_forward.is_empty())
            .then_some(memory)
        })
        .collect();
    if days.is_empty() {
        return None;
    }
    Some((
        wind_pi_feat::memory::store::render_days(&days),
        app.settings.memory.daily_tokens,
    ))
}


/// One line per process that recently wrote through this store.
fn render_instances(rows: &[wind_pi_base::session::store::InstanceRow]) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default();
    let mut lines = vec!["instances that wrote in the last 5 minutes:".to_string()];
    for row in rows {
        let age = now.saturating_sub(row.last_seen_ms);
        lines.push(format!(
            "  {:<14} {} session(s), last write {} ago",
            row.instance,
            row.sessions,
            if age < 1000 {
                "just now".to_string()
            } else {
                format!("{}s", age / 1000)
            }
        ));
    }
    lines.join(
        "
",
    )
}

/// One line per node, the current one marked, for `/plan`.
fn render_plan(plan: &wind_pi_feat::agent::plan::Plan) -> String {
    let mut lines = vec![format!(
        "{} (revision {}, {:?})",
        plan.objective,
        plan.revision,
        plan.status()
    )];
    for (index, node) in plan.nodes.iter().enumerate() {
        let mark = if node.status.as_str() == "running" {
            "→"
        } else {
            " "
        };
        lines.push(format!(
            "{mark} {:>2}. {} [{}]{}",
            index + 1,
            node.title,
            node.status.as_str(),
            match (&node.tool_hint, &node.result) {
                (Some(hint), _) => format!(" — {hint}"),
                (None, Some(result)) => format!(" — {result}"),
                (None, None) => String::new(),
            }
        ));
    }
    lines.join("\n")
}

/// Appends a message through the session lock and turns a fork into a notice.
///
/// A write can land in a different session: another instance appended while
/// this one was open, so the store refused the write and the manager continued
/// on a fork of the other instance's branch. The user must know, otherwise the
/// transcript silently stops matching the file they think they are in.
fn append_to_session(
    session: &Option<Arc<StdMutex<SessionManager>>>,
    message: &Message,
    ui_tx: &UnboundedSender<UiEvent>,
) {
    let Some(session) = session else {
        return;
    };
    let Ok(mut manager) = session.lock() else {
        return;
    };
    if let Err(error) = manager.append_message(message.clone()) {
        let _ = ui_tx.send(UiEvent::Notice(format!(
            "could not save the session: {error:#}"
        )));
        return;
    }
    if let Some(notice) = manager.take_fork_notice() {
        let _ = ui_tx.send(UiEvent::Notice(format!(
            "another instance changed session {}; continued in a new session {}",
            short_id(&notice.from),
            short_id(&notice.to)
        )));
    }
}

/// First eight characters of a session id, enough to recognise one in a notice.
fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

struct Session {
    provider: Arc<AnyProvider>,
    tools: Arc<ToolRegistry>,
    system_prompt: String,
    cwd: PathBuf,
    context: Arc<Mutex<AgentContext>>,
    session: Option<Arc<StdMutex<SessionManager>>>,
    store: Arc<dyn wind_pi_base::session::SessionStore>,
    faces: Arc<wind_pi_kern::Registry>,
    reflector: wind_pi_feat::agent::reflect::Reflector,
    /// The planner resolved at startup (from config, including `--planner`).
    /// Settings set mid-run (via `/goal`) take precedence; this is the fallback
    /// when the config file leaves `planner` unset.
    startup_planner: wind_pi_feat::agent::planner::Planner,
    /// One layered evaluation at a time: a `turn`-mode run would otherwise
    /// start a second evaluator while the first is still reading the store.
    eval_in_flight: Arc<AtomicBool>,
    ui_tx: UnboundedSender<UiEvent>,
}

impl Session {
    /// Starts one agent run in the background; results arrive as `UiEvent`s.
    fn spawn(&self, app: &mut App, input: String, images: Vec<wind_pi_base::ai::types::Image>) {
        let (approval_tx, mut approval_rx) = tokio::sync::mpsc::unbounded_channel();
        let approval = ApprovalHandle::new(approval_tx);
        let approval_ui = self.ui_tx.clone();
        tokio::spawn(async move {
            while let Some(request) = approval_rx.recv().await {
                if approval_ui.send(UiEvent::ApprovalRequest(request)).is_err() {
                    break;
                }
            }
        });
        let (question_tx, mut question_rx) = tokio::sync::mpsc::unbounded_channel();
        let questions = QuestionHandle::new(question_tx);
        let question_ui = self.ui_tx.clone();
        tokio::spawn(async move {
            while let Some(request) = question_rx.recv().await {
                if question_ui.send(UiEvent::QuestionRequest(request)).is_err() {
                    break;
                }
            }
        });
        // Plan-driven execution stack, assembled from this session's host
        // handles. Disabled when the planner is static — zero extra work.
        let planner_face = self
            .faces
            .resolve_typed_arc::<dyn wind_pi_kern::ports::planner::PlannerPort>("planner");
        // Goal mode needs the analysis to produce criteria; force it on so a
        // `--goal` run cannot silently fail as unreachable. Computed before the
        // stack is assembled so both the assembly and the planning pass agree.
        // Settings set mid-run (`/goal on` -> planner=recursive) take
        // precedence; when the config file leaves `planner` unset, fall back to
        // the value resolved at startup (which honours `--planner`).
        let planning_on = match app.settings.planner.as_deref() {
            Some("recursive") => true,
            Some(_) => false,
            None => self.startup_planner == wind_pi_feat::agent::planner::Planner::Recursive,
        };
        let goal_enabled = planning_on && app.settings.goal_enabled.unwrap_or(false);
        let planner_analyze = app.settings.planner_analyze.unwrap_or(false) || goal_enabled;
        let planning = wind_pi_feat::planning::assemble(
            self.session.clone(),
            self.tools.clone(),
            wind_pi_base::tools::ToolContext::new(self.cwd.clone()),
            planner_face.unwrap_or_else(|| {
                Arc::new(wind_pi_feat::planning::NoPlanner)
                    as Arc<dyn wind_pi_kern::ports::planner::PlannerPort>
            }),
            app.settings.max_revisions.unwrap_or(2),
            goal_enabled,
        );
        let plan_driver = if planning_on {
            Some(planning.driver)
        } else {
            None
        };
        let goal_loop = if goal_enabled {
            Some(planning.goal_loop)
        } else {
            None
        };
        let mut agent_config = AgentConfig {
            system_prompt: self.system_prompt.clone(),
            max_turns: app.settings.max_turns,
            cwd: self.cwd.clone(),
            cancel: CancellationToken::new(),
            context_tokens: app.settings.context_budget(),
            approval: Some(approval),
            grants: app.grants.clone(),
            questions: Some(questions),
            queue: app.queue.clone(),
            compaction: app.settings.compaction.clone(),
            reflector: self.reflector,
            budget_face: self
                .faces
                .resolve_typed_arc::<dyn wind_pi_kern::ports::budget::BudgetPort>("budget"),
            reflector_face: self
                .faces
                .resolve_typed_arc::<dyn wind_pi_kern::ports::reflector::ReflectorPort>(
                    "reflector",
                ),
            hook_registry: Some(self.faces.clone()),
            plan_driver: plan_driver.clone(),
            goal_loop: goal_loop.clone(),
        };
        app.cancel = Some(agent_config.cancel.clone());
        // The prompt about to be used is the system prompt built earlier, so
        // this is the moment the injected facts are actually seen. Recorded in
        // memory only; it is persisted with the next write.
        app.memory.mark_used(app.settings.memory.budget_tokens());
        let model = app.settings.to_model();
        let compaction = app.settings.compaction.clone();
        let context_window = app.settings.context_budget();
        // `goal_enabled` and `planner_analyze` were normalised before the
        // planning stack was assembled.

        let planner = if planning_on {
            wind_pi_feat::agent::planner::Planner::Recursive
        } else {
            wind_pi_feat::agent::planner::Planner::Static
        };
        let provider = self.provider.clone();
        let tools = self.tools.clone();
        let context = self.context.clone();
        let session = self.session.clone();
        let ui_tx = self.ui_tx.clone();

        tokio::spawn(async move {
            // If this task panics, PromptDone never arrives and the interface
            // keeps running=true forever: Enter only queues, nothing is sent,
            // and the prompt looks dead until the program is closed. The guard
            // turns a lost task into an ordinary failed turn.
            let mut done = PromptGuard::new(ui_tx.clone());
            let mut listener = ChannelListener::new(ui_tx.clone(), session.clone());
            let mut guard = context.lock().await;
            if compaction.enabled {
                match wind_pi_base::compaction::maybe_compact(
                    &*provider,
                    &model,
                    &mut guard.messages,
                    session.as_deref(),
                    &compaction,
                    context_window,
                )
                .await
                {
                    Ok(Some(outcome)) => {
                        let _ = ui_tx.send(UiEvent::Notice(format!(
                            "compacted {} -> {} messages",
                            outcome.messages_before, outcome.messages_after
                        )));
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let _ =
                            ui_tx.send(UiEvent::Notice(format!("compaction failed: {error:#}")));
                    }
                }
            }
            // Planning happens before the first message of a session and is
            // reused afterwards: a plan already in the entries (after --resume)
            // is injected instead of being regenerated and billed again.
            if planner == wind_pi_feat::agent::planner::Planner::Recursive {
                let existing = session
                    .as_ref()
                    .and_then(|session| session.lock().ok().and_then(|manager| manager.plan()));
                match existing {
                    Some(plan) => {
                        agent_config.system_prompt.push_str(
                            "

",
                        );
                        agent_config
                            .system_prompt
                            .push_str(&wind_pi_feat::agent::planner::outline(&plan));
                    }
                    None => {
                        let planner_result = async {
                            let mut plan =
                                wind_pi_feat::agent::planner::generate(&*provider, &model, &input)
                                    .await?;
                            // Goal mode needs a definition of done before any
                            // step runs, so analyze first and derive criteria.
                            if goal_enabled
                                && planner_analyze
                                && let Ok(analysis) = wind_pi_feat::agent::planner::analyze(
                                    &*provider, &model, &input,
                                )
                                .await
                            {
                                plan.goal_criteria =
                                    wind_pi_feat::goal_loop::criteria_from(&analysis);
                                plan.analysis = Some(analysis.clone());
                                if let Some(session) = &session
                                    && let Ok(mut manager) = session.lock()
                                {
                                    let _ = manager.record_plan_analysis(&analysis);
                                }
                            }
                            Ok::<_, anyhow::Error>(plan)
                        }
                        .await;
                        match planner_result {
                            Ok(plan) => {
                                if let Some(session) = &session
                                    && let Ok(mut manager) = session.lock()
                                {
                                    let _ = manager.start_plan(&plan);
                                }
                                // The stack was assembled before the plan
                                // existed; hand it the fresh plan now.
                                if let Some(driver) = &plan_driver {
                                    driver.lock().await.adopt(plan.clone());
                                }
                                if let Some(goal) = &goal_loop {
                                    goal.lock().await.seed(&plan);
                                }
                                agent_config.system_prompt.push_str(
                                    "

",
                                );
                                agent_config
                                    .system_prompt
                                    .push_str(&wind_pi_feat::agent::planner::outline(&plan));
                                let _ = ui_tx.send(UiEvent::Notice(format!(
                                    "plan: {} step(s)",
                                    plan.nodes.len()
                                )));
                            }
                            Err(error) => {
                                let _ = ui_tx
                                    .send(UiEvent::Notice(format!("planning failed: {error:#}")));
                            }
                        }
                    }
                }
            }
            let user = Message::User {
                content: input,
                images,
                timestamp: now_millis(),
            };
            append_to_session(&session, &user, &ui_tx);
            guard.messages.push(user);
            let result = run_agent_loop(
                &*provider,
                &model,
                &tools,
                &agent_config,
                &mut guard,
                &mut listener,
            )
            .await;
            drop(guard);
            done.send(result.map_err(|error| format!("{error:#}")));
        });
    }
}

/// Sends PromptDone exactly once, even when the run panics.
///
/// The running flag is the interface's only notion of "a turn is in flight" and
/// while it is set Enter queues instead of sending. A task that dies without the
/// event therefore wedges the prompt with no way out but quitting.
struct PromptGuard {
    tx: UnboundedSender<UiEvent>,
    sent: bool,
}

impl PromptGuard {
    fn new(tx: UnboundedSender<UiEvent>) -> Self {
        Self { tx, sent: false }
    }

    fn send(&mut self, result: Result<(), String>) {
        self.sent = true;
        let _ = self.tx.send(UiEvent::PromptDone(result));
    }
}

impl Drop for PromptGuard {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.tx.send(UiEvent::PromptDone(Err(
                "the run ended without a result".to_string()
            )));
        }
    }
}

/// The session `/session <id>` names, as the id and the handle `resume_session`
/// wants.
///
/// `find` is the one place a reference becomes an id: it accepts a full id, an
/// id prefix, and (for the file backend) a file name, so what `/session list`
/// prints is enough to type. Backends without a per-session file (SQLite) use
/// the id as the handle, which `resume_session` resolves back again.
fn switch_target(
    store: &dyn wind_pi_base::session::SessionStore,
    cwd: &str,
    reference: &str,
) -> Result<(String, PathBuf), String> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err("usage: /session [list|continue|<id>]".to_string());
    }
    let id = store
        .find(cwd, reference)
        .map_err(|error| format!("{error:#}"))?;
    let path = store.location(&id).unwrap_or_else(|| PathBuf::from(&id));
    Ok((id, path))
}

/// Copies the active branch at `target` (or the latest user message) into a new
/// session and makes it current.
/// Switches the loaded session, handing the old one's announcement back and
/// announcing the new one.
///
/// Without this, another instance opening the session this TUI just left sees
/// no holder and writes into it; the announcement is what turns that into a
/// takeover request.
/// Switches the running session to `path` and restores its transcript.
///
/// Shared by `/session resume` (the picker), `/session continue` (the most recent
/// other session), and `/session import` forks.
async fn resume_session(
    app: &mut App,
    session_state: &mut Session,
    config: &Config,
    path: PathBuf,
) {
    if session_state.session.is_none() {
        app.push_notice("sessions are disabled (--no-session)");
        return;
    }
    // The pickers hand us a backend handle: a real file path for JSONL, the id
    // for SQLite. `find` accepts either, and JSONL's `load` only resolves ids,
    // so the handle must be turned into an id before opening.
    let reference = path.to_string_lossy().into_owned();
    let id = match session_state
        .store
        .find(&session_state.cwd.to_string_lossy(), &reference)
    {
        Ok(id) => id,
        Err(error) => {
            app.push_error(format!("{error:#}"));
            return;
        }
    };
    match SessionManager::open_with(session_state.store.clone(), &id) {
        Ok(manager) => {
            let messages = manager.messages();
            let name = manager.name();
            let mut system_prompt = manager.system_prompt().unwrap_or_else(|| {
                let context_files = wind_pi_feat::prompt::load_context_files(&app.cwd);
                wind_pi_feat::prompt::build_system_prompt(
                    &config.cwd,
                    &session_state.tools.specs(),
                    &context_files,
                )
            });
            // A session file predating the sections would otherwise resume without them.
            wind_pi_feat::context::append_system_sections(
                &mut system_prompt,
                &app.resources,
                &session_state.tools,
                &app.memory,
                app.settings.memory.budget_tokens(),
                app.recall_query.as_deref(),
                app.settings.context_budget(),
            );
            replace_session(app, session_state, manager);
            *session_state.context.lock().await = AgentContext {
                messages: messages.clone(),
            };
            session_state.system_prompt = system_prompt;
            app.restore_transcript(&messages);
            // Approvals belong to the session being left.
            app.grants.clear();
            app.session_path = Some(path);
            app.session_name = name;
            app.push_notice("resumed session");
        }
        Err(error) => app.push_error(format!("{error:#}")),
    }
}

/// The newest session other than the one in use, for `/session continue`.
///
/// `store.list` already orders by last write, so the first hit is the one the
/// user most likely wants; switching to the session they are already in would
/// be a no-op that looks like a failure.
fn most_recent_other(
    sessions: &[wind_pi_base::session::SessionSummary],
    current: Option<&str>,
) -> Option<PathBuf> {
    sessions
        .iter()
        .find(|session| Some(session.id.as_str()) != current)
        .map(|session| session.path.clone())
}

/// `<name>  <id8>  <n> msgs  <age>` lines for `/session list`; `*` marks the
/// session in use so `/session continue` is obviously a switch, and the short
/// id is what `/session <id>` takes.
fn render_recent_sessions(
    sessions: &[wind_pi_base::session::SessionSummary],
    current: Option<&str>,
    limit: usize,
) -> String {
    let mut lines = vec!["Recent sessions:".to_string()];
    for session in sessions.iter().take(limit) {
        let label = session.name.as_deref().unwrap_or(session.label.as_str());
        let mark = if Some(session.id.as_str()) == current {
            "*"
        } else {
            " "
        };
        lines.push(format!(
            " {mark} {label:<30} {:<8} {:>3} msgs  {}",
            session.id.chars().take(8).collect::<String>(),
            session.messages,
            age_of(session.modified_ms)
        ));
    }
    lines.push(
        "   /session <id> switches to one (a prefix is enough); /session continue takes the newest other; * marks this one"
            .to_string(),
    );
    lines.join("\n")
}

fn age_of(modified_ms: u64) -> String {
    let now = now_millis();
    if modified_ms == 0 || now <= 0 {
        return "just now".to_string();
    }
    let now = now as u64;
    if modified_ms > now {
        return "just now".to_string();
    }
    let secs = (now - modified_ms) / 1000;
    match secs {
        0..=59 => format!("{secs}s ago"),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

fn replace_session(app: &mut App, session_state: &Session, manager: SessionManager) {
    if let Some(session) = &session_state.session {
        let _ = session.lock().expect("session lock").release();
    }
    if let Err(error) = manager.announce() {
        app.push_error(format!("could not announce the session: {error:#}"));
    }
    if let Some(session) = &session_state.session {
        *session.lock().expect("session lock") = manager;
    }
}

async fn fork_from(
    app: &mut App,
    session_state: &Session,
    sessions_dir: &std::path::Path,
    target: Option<String>,
) {
    let Some(session) = &session_state.session else {
        app.push_notice("sessions are disabled (--no-session)");
        return;
    };
    let target = target.or_else(|| {
        session
            .lock()
            .expect("session lock")
            .branch()
            .iter()
            .rev()
            .find_map(|entry| match &entry.data {
                wind_pi_base::session::EntryData::Message {
                    message: Message::User { .. },
                } => Some(entry.id.clone()),
                _ => None,
            })
    });
    let Some(target) = target else {
        app.push_notice("no user message to fork from");
        return;
    };
    let source = session.lock().expect("session lock").path().to_path_buf();
    match SessionManager::fork_at(&source, &app.cwd, sessions_dir, &target) {
        Ok(manager) => {
            let path = manager.path().to_path_buf();
            let messages = manager.messages();
            let name = manager.name();
            replace_session(app, session_state, manager);
            *session_state.context.lock().await = AgentContext {
                messages: messages.clone(),
            };
            app.restore_transcript(&messages);
            app.session_path = Some(path);
            app.session_name = name;
            app.push_notice(format!("forked at {target}"));
        }
        Err(error) => app.push_error(format!("{error:#}")),
    }
}

/// Reloads settings, resources, keybindings, and the system prompt from disk.
fn reload_environment(
    config: &Config,
    app: &mut App,
    session_state: &mut Session,
    trusted: bool,
) -> Result<(), String> {
    let settings = if trusted {
        Settings::load_layered(&app.cwd)
    } else {
        Settings::load()
    }
    .map_err(|error| format!("{error:#}"))?;
    app.apply_settings(settings);

    let context_files = if config.no_context_files {
        Vec::new()
    } else {
        wind_pi_feat::prompt::load_context_files(&app.cwd)
    };
    let mut prompt = config.system_prompt.clone().unwrap_or_else(|| {
        wind_pi_feat::prompt::build_system_prompt(
            &app.cwd,
            &session_state.tools.specs(),
            &context_files,
        )
    });
    for extra in &config.append_system_prompt {
        prompt.push_str(
            "

",
        );
        prompt.push_str(extra);
    }
    let resources = wind_pi_feat::resources::Resources::load(
        &wind_pi_feat::resources::LoadOptions::from_config_at(config, &app.cwd, trusted),
    );
    // Reload is how a hand-edited memory file gets picked up, so it has to
    // happen before the section is rendered below. The switch survives it.
    let memory_was_on = !app.memory.is_disabled();
    app.set_memory(reload_memory(config, &app.cwd, memory_was_on));
    wind_pi_feat::context::append_system_sections(
        &mut prompt,
        &resources,
        &session_state.tools,
        &app.memory,
        app.settings.memory.budget_tokens(),
        app.recall_query.as_deref(),
        app.settings.context_budget(),
    );
    app.set_resources(resources);

    let keybindings_path = Settings::default_path().with_file_name("keybindings.json");
    let (keys, warnings) = crate::keybindings::KeyBindings::load(&keybindings_path);
    app.set_keybindings(keys);
    for warning in warnings {
        app.push_notice(warning);
    }

    session_state.system_prompt = prompt;
    app.push_notice("reloaded settings, resources, and keybindings");
    Ok(())
}

/// Turns agent callbacks into interface events.
struct ChannelListener {
    tx: UnboundedSender<UiEvent>,
    channel: Box<dyn ChannelPort>,
    session: Option<Arc<StdMutex<SessionManager>>>,
    tool_started: Option<Instant>,
}

impl ChannelListener {
    fn new(tx: UnboundedSender<UiEvent>, session: Option<Arc<StdMutex<SessionManager>>>) -> Self {
        Self {
            channel: Box::new(TuiChannel::new(tx.clone())),
            tx,
            session,
            tool_started: None,
        }
    }

    /// Sends one render event through the `channel` face.
    fn send(&self, event: RenderEvent) {
        let _ = self.channel.send(&PortEvent {
            kind: "ui".to_string(),
            text: event.encode(),
        });
    }
}

impl AgentListener for ChannelListener {
    fn on_text_delta(&mut self, delta: &str) {
        self.send(RenderEvent::TextDelta {
            delta: delta.to_string(),
        });
    }

    fn on_tool_start(&mut self, call: &ToolCall) {
        self.tool_started = Some(Instant::now());
        self.send(RenderEvent::ToolStart {
            id: call.id.clone(),
            name: call.name.clone(),
            summary: summarize_call(call),
            args: call.arguments.to_string(),
        });
    }

    fn on_tool_end(&mut self, call: &ToolCall, output: &ToolOutput) {
        let elapsed = self
            .tool_started
            .take()
            .map_or(0.0, |started| started.elapsed().as_secs_f64());
        self.send(RenderEvent::ToolEnd {
            id: call.id.clone(),
            ok: !output.is_error,
            elapsed,
            summary: summarize_output(&call.name, output),
            detail: output.text.clone(),
        });
    }

    fn on_message(&mut self, message: &Message) {
        append_to_session(&self.session, message, &self.tx);
    }

    fn on_assistant_message(&mut self, message: &AssistantMessage) {
        self.send(RenderEvent::AssistantMessage {
            input: message.usage.input,
            output: message.usage.output,
            cache_read: message.usage.cache_read,
            cache_write: message.usage.cache_write,
            has_tool_calls: !message.tool_calls().is_empty(),
        });
    }

    fn on_plan_step(&mut self, id: &str, title: &str, done: bool) {
        let mark = if done { "done" } else { "now" };
        self.send(RenderEvent::Notice {
            text: format!("plan [{mark}] {id}: {title}"),
        });
    }

    fn on_plan_verdict(&mut self, verdict: &wind_pi_base::plan::PlanVerdict) {
        self.send(RenderEvent::Notice {
            text: format!(
                "plan verdict: {:.0}% steps, {:.0}% checks passed, {} tokens",
                verdict.completion_rate() * 100.0,
                verdict.pass_rate() * 100.0,
                verdict.tokens
            ),
        });
    }

    fn on_plan_replanned(&mut self, revision: u32, reason: &str) {
        self.send(RenderEvent::Notice {
            text: format!("plan replanned (revision {revision}): {reason}"),
        });
    }

    fn on_goal_outcome(&mut self, outcome: &wind_pi_base::plan::GoalOutcome) {
        self.send(RenderEvent::Notice {
            text: format!(
                "goal: {}",
                serde_json::to_string(outcome).unwrap_or_default()
            ),
        });
    }
}

fn summarize_output(tool: &str, output: &ToolOutput) -> String {
    let text = output.text.trim_end();
    if output.is_error {
        let first = text.lines().next().unwrap_or("failed");
        return format!("error, {}", truncate_chars(first, 100));
    }
    let details = output.details.as_ref();
    let count = |key: &str| {
        details
            .and_then(|details| details.get(key))
            .and_then(Value::as_u64)
    };
    let flag = |key: &str| {
        details
            .and_then(|details| details.get(key))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    match tool {
        "bash" | "powershell" => {
            let exit = count("exit_code");
            let lines = text.lines().count();
            let suffix = if flag("truncated") {
                " (truncated)"
            } else {
                ""
            };
            match exit {
                Some(code) => format!("exit {code}, {lines} lines{suffix}"),
                None => format!("{lines} lines{suffix}"),
            }
        }
        "read" => {
            let total = count("total_lines");
            let shown = count("output_lines");
            match (total, shown) {
                (Some(total), Some(shown)) => {
                    format!(
                        "{shown}/{total} lines{}",
                        if flag("truncated") {
                            " (truncated)"
                        } else {
                            ""
                        }
                    )
                }
                _ => byte_summary(text),
            }
        }
        "edit" => match count("replacements") {
            Some(replacements) => format!("{replacements} replacements"),
            None => byte_summary(text),
        },
        "grep" | "find" => match count("matches") {
            Some(0) => "no matches".to_string(),
            Some(matches) => {
                format!(
                    "{matches} matches{}",
                    if flag("truncated") {
                        " (truncated)"
                    } else {
                        ""
                    }
                )
            }
            None => byte_summary(text),
        },
        "ls" => match (count("entries"), count("shown")) {
            (Some(entries), Some(shown)) => {
                format!(
                    "{shown}/{entries} entries{}",
                    if flag("truncated") {
                        " (truncated)"
                    } else {
                        ""
                    }
                )
            }
            _ => byte_summary(text),
        },
        "ask_question" => "answered".to_string(),
        _ => byte_summary(text),
    }
}

/// Lines and bytes, used when a tool reports no structured details.
fn byte_summary(text: &str) -> String {
    if text.is_empty() {
        return "empty".to_string();
    }
    let lines = text.lines().count();
    if lines == 1 {
        format!("{} bytes", text.len())
    } else {
        format!("{lines} lines, {} bytes", text.len())
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    format!("{}...", text.chars().take(max_chars).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_sessions_mark_the_current_one_and_cap_the_list() {
        let summary = |id: &str, messages: usize| wind_pi_base::session::SessionSummary {
            path: PathBuf::from(id),
            label: id.chars().take(8).collect(),
            id: id.to_string(),
            name: None,
            messages,
            modified_ms: 0,
        };
        let sessions: Vec<_> = (0..12)
            .map(|index| summary(&format!("session{index}"), index))
            .collect();
        let text = render_recent_sessions(&sessions, Some("session1"), 10);
        let lines: Vec<&str> = text.lines().collect();
        // Header + ten rows + the hint line: the eleventh session is dropped.
        assert_eq!(lines.len(), 12);
        assert!(!lines[1].trim_start().starts_with('*'), "{:?}", lines[1]);
        assert!(lines[2].trim_start().starts_with('*'), "{:?}", lines[2]);
        assert!(lines[2].contains("session1"));
        assert!(!text.contains("session10"));
    }

    #[test]
    fn session_list_reads_a_real_store() {
        use wind_pi_base::session::{SESSION_VERSION, SessionHeader, SessionStore, SqliteStore};

        let dir = std::env::temp_dir().join(format!("wind-pi-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = SqliteStore::open(dir.join("sessions.db")).unwrap();
        for (id, cwd) in [("aaa-1", "/work"), ("bbb-2", "/work"), ("ccc-3", "/other")] {
            store
                .create(&SessionHeader {
                    kind: "session".to_string(),
                    version: SESSION_VERSION,
                    id: id.to_string(),
                    timestamp: "2026-01-01T00:00:00.000Z".to_string(),
                    cwd: cwd.to_string(),
                    parent_session: None,
                    leaf_id: None,
                })
                .unwrap();
        }
        let sessions = store.list("/work").unwrap();
        assert_eq!(sessions.len(), 2, "only this directory's sessions");
        let text = render_recent_sessions(&sessions, Some("bbb-2"), 10);
        assert!(text.contains("aaa-1"), "got {text}");
        assert!(text.contains("bbb-2"), "got {text}");
        assert!(!text.contains("ccc-3"), "other directories stay out");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_switch_resolves_a_prefix_and_rejects_an_unknown_id() {
        use wind_pi_base::session::{SESSION_VERSION, SessionHeader, SessionStore, SqliteStore};

        let dir = std::env::temp_dir().join(format!("wind-pi-switch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = SqliteStore::open(dir.join("sessions.db")).unwrap();
        for id in ["d41d8cd9-aaaa", "d41d8cd9-bbbb"] {
            store
                .create(&SessionHeader {
                    kind: "session".to_string(),
                    version: SESSION_VERSION,
                    id: id.to_string(),
                    timestamp: "2026-01-01T00:00:00.000Z".to_string(),
                    cwd: "/work".to_string(),
                    parent_session: None,
                    leaf_id: None,
                })
                .unwrap();
        }
        // The eight characters `/session list` prints are enough; the handle
        // for a database backend is the id itself.
        let (id, path) = switch_target(&store, "/work", "d41d8cd9-aaaa").unwrap();
        assert_eq!(id, "d41d8cd9-aaaa");
        assert_eq!(path, PathBuf::from("d41d8cd9-aaaa"));
        // An unknown reference is an error the user can read, not a silent no-op.
        let error = switch_target(&store, "/work", "nonexistent").unwrap_err();
        assert!(error.contains("nonexistent"), "got {error}");
        assert!(switch_target(&store, "/work", "  ").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn continue_picks_the_newest_session_that_is_not_current() {
        let summary = |id: &str| wind_pi_base::session::SessionSummary {
            path: PathBuf::from(format!("/sessions/{id}.jsonl")),
            label: id.to_string(),
            id: id.to_string(),
            name: None,
            messages: 1,
            modified_ms: 0,
        };
        let sessions = vec![summary("newest"), summary("older"), summary("oldest")];
        assert_eq!(
            most_recent_other(&sessions, Some("older")),
            Some(PathBuf::from("/sessions/newest.jsonl"))
        );
        assert_eq!(
            most_recent_other(&sessions, Some("newest")),
            Some(PathBuf::from("/sessions/older.jsonl"))
        );
        assert_eq!(
            most_recent_other(&sessions, None),
            Some(PathBuf::from("/sessions/newest.jsonl"))
        );
        assert_eq!(most_recent_other(&sessions[..1], Some("newest")), None);
        assert_eq!(most_recent_other(&[], None), None);
    }

    #[test]
    fn ages_are_humanized() {
        assert_eq!(age_of(0), "just now");
        let now = now_millis() as u64;
        assert!(age_of(now - 5_000).ends_with("s ago"));
        assert_eq!(age_of(now - 90_000), "1m ago");
        assert_eq!(age_of(now - 3 * 3_600_000), "3h ago");
        assert_eq!(age_of(now - 2 * 86_400_000), "2d ago");
    }

    #[test]
    fn summarizes_successful_and_failed_output() {
        assert_eq!(summarize_output("read", &ToolOutput::ok("one")), "3 bytes");
        assert_eq!(
            summarize_output("read", &ToolOutput::ok("one\ntwo")),
            "2 lines, 7 bytes"
        );
        assert_eq!(summarize_output("read", &ToolOutput::ok("")), "empty");
        assert_eq!(
            summarize_output("read", &ToolOutput::error("Could not read file")),
            "error, Could not read file"
        );
    }

    #[test]
    fn per_tool_details_drive_the_result_summary() {
        let bash = ToolOutput::ok("a\nb").with_details(serde_json::json!({"exit_code": 2}));
        assert_eq!(summarize_output("bash", &bash), "exit 2, 2 lines");
        // `powershell` runs through the same shell runner, so it reports the
        // same details and deserves the same summary instead of a byte count.
        assert_eq!(summarize_output("powershell", &bash), "exit 2, 2 lines");

        let read = ToolOutput::ok("x").with_details(serde_json::json!({
            "total_lines": 900, "output_lines": 200, "truncated": true
        }));
        assert_eq!(summarize_output("read", &read), "200/900 lines (truncated)");

        let edit = ToolOutput::ok("ok").with_details(serde_json::json!({"replacements": 3}));
        assert_eq!(summarize_output("edit", &edit), "3 replacements");

        let grep = ToolOutput::ok("a\nb").with_details(serde_json::json!({"matches": 2}));
        assert_eq!(summarize_output("grep", &grep), "2 matches");

        let find = ToolOutput::ok("No files found").with_details(serde_json::json!({"matches": 0}));
        assert_eq!(summarize_output("find", &find), "no matches");

        let ls = ToolOutput::ok("a\nb").with_details(serde_json::json!({
            "entries": 40, "shown": 2, "truncated": true
        }));
        assert_eq!(summarize_output("ls", &ls), "2/40 entries (truncated)");
    }

    #[test]
    fn truncates_long_error_lines() {
        let long = "x".repeat(200);
        let summary = summarize_output("read", &ToolOutput::error(&long));
        assert!(summary.chars().count() <= 110);
        assert!(summary.ends_with("..."));
    }

    #[test]
    fn the_reset_sequence_undoes_every_reporting_mode() {
        for mode in ["1000l", "1002l", "1003l", "1006l", "1015l", "1004l"] {
            assert!(REPORTING_OFF.contains(mode), "entry leaves {mode} on");
            assert!(TERMINAL_RESET.contains(mode), "exit leaves {mode} on");
        }
        // Bracketed paste is enabled right after the entry sequence, so only
        // the exit path and the panic hook may undo it.
        assert!(TERMINAL_RESET.contains("2004l"));
        assert!(!REPORTING_OFF.contains("2004l"));
    }

    #[cfg(windows)]
    #[test]
    fn the_console_mode_helper_clears_pointer_and_line_input() {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, ENABLE_EXTENDED_FLAGS, ENABLE_LINE_INPUT, ENABLE_MOUSE_INPUT,
            ENABLE_PROCESSED_INPUT, ENABLE_QUICK_EDIT_MODE, ENABLE_VIRTUAL_TERMINAL_INPUT,
        };

        let dirty = ENABLE_ECHO_INPUT
            | ENABLE_LINE_INPUT
            | ENABLE_PROCESSED_INPUT
            | ENABLE_MOUSE_INPUT
            | ENABLE_QUICK_EDIT_MODE
            | ENABLE_VIRTUAL_TERMINAL_INPUT;
        let clean = tui_console_mode(dirty);
        assert_eq!(clean & CONSOLE_BITS_OFF, 0, "every bit must be cleared");
        assert_eq!(
            clean & ENABLE_VIRTUAL_TERMINAL_INPUT,
            0,
            "VT input turns PageUp into Esc + [5~ characters"
        );
        assert_ne!(
            clean & ENABLE_EXTENDED_FLAGS,
            0,
            "quick-edit only takes effect with the extended flags"
        );
        // A mode that is already clean stays that way, so the tick that
        // re-applies it cannot churn the console every 100ms.
        assert_eq!(tui_console_mode(clean), clean);
    }

    #[cfg(windows)]
    #[test]
    fn the_console_guard_repairs_a_mode_something_else_changed() {
        use windows_sys::Win32::System::Console::{
            ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode, SetConsoleMode,
        };

        // `cargo test` may run without a console (piped stdin, CI), and then a
        // refusal is the right outcome. What must never happen is a guard that
        // reports success while the console keeps the bits on.
        let Ok(mut guard) = ConsoleInputGuard::disable() else {
            return;
        };
        let mut mode = 0u32;
        // SAFETY: the guard holds a live console handle.
        assert_ne!(unsafe { GetConsoleMode(guard.handle, &mut mode) }, 0);
        assert_eq!(mode & CONSOLE_BITS_OFF, 0, "entry must clear the bits");
        // Another process attached to the console puts quick-edit and echo
        // back; the next check has to repair them.
        // SAFETY: same handle.
        assert_ne!(
            unsafe { SetConsoleMode(guard.handle, mode | CONSOLE_BITS_OFF) },
            0
        );
        guard.assert_clean();
        // SAFETY: same handle.
        assert_ne!(unsafe { GetConsoleMode(guard.handle, &mut mode) }, 0);
        assert_eq!(mode & CONSOLE_BITS_OFF, 0, "the tick must repair the mode");
        assert_eq!(
            mode & ENABLE_VIRTUAL_TERMINAL_INPUT,
            0,
            "the tick must also undo VT input, or PageUp inserts [5~ into the prompt"
        );
    }

    #[cfg(windows)]
    #[test]
    fn releasing_the_console_never_restores_vt_input() {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, ENABLE_EXTENDED_FLAGS, ENABLE_VIRTUAL_TERMINAL_INPUT,
        };

        let dirty = ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_ECHO_INPUT;
        let restored = restored_console_mode(dirty);
        assert_eq!(restored & ENABLE_VIRTUAL_TERMINAL_INPUT, 0);
        assert_ne!(
            restored & ENABLE_ECHO_INPUT,
            0,
            "unrelated bits are preserved"
        );
        assert_eq!(
            restored_console_mode(ENABLE_EXTENDED_FLAGS),
            ENABLE_EXTENDED_FLAGS
        );
    }

    #[test]
    fn a_render_does_not_swallow_the_repaint_request() {
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work/dir"),
            PathBuf::from("/work/dir/config.json"),
        );
        // A fresh app owes a frame.
        assert!(app.take_paint());
        assert!(!app.take_paint(), "the request is spent once");

        // Streaming text asks for the next one without drawing it, which is
        // what keeps a thousand deltas a second down to ten frames.
        app.handle_ui_event(UiEvent::TextDelta("hello".to_string()));
        // Building the cached transcript lines is part of rendering, and it
        // clears `dirty`; it must not clear the request to paint.
        let _ = app.lines();
        assert!(
            app.take_paint(),
            "rendering or caching must not spend the repaint request"
        );
    }

    #[test]
    fn daily_memory_is_injected_only_on_a_recall_and_only_when_allowed() {
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work/dir"),
            PathBuf::from("/work/dir/config.json"),
        );
        assert!(!daily_is_injected(&app), "an ordinary turn carries no L2");
        app.recall_inject = true;
        assert!(daily_is_injected(&app), "a recall asks for the day summaries");
        app.settings.memory.inject_daily = false;
        assert!(!daily_is_injected(&app), "the switch still vetoes a recall");
        app.settings.memory.inject_daily = true;
        app.recall_inject = false;
        assert!(!daily_is_injected(&app), "the door is one-shot");
    }

    #[test]
    fn zero_days_carries_no_daily_section() {
        let root = std::env::temp_dir().join(format!("wind-pi-days-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths = wind_pi_feat::memory::MemoryPaths::for_cwd(&root);
        let today = wind_pi_feat::memory::store::today();
        let mut day = wind_pi_feat::memory::DailyMemory::new(&today, 1);
        day.highlights.push("a highlight".to_string());
        wind_pi_feat::memory::store::write_day(&paths, &day).unwrap();

        let mut settings = Settings::default();
        settings.memory.days_to_inject = 0;
        let mut app = App::new(settings, root.clone(), root.join("config.json"));
        app.recall_inject = true;
        assert!(daily_is_injected(&app), "a recall still asks for L2");
        assert!(
            daily_section(&app, &paths, now_seconds()).is_none(),
            "zero days means the setting can actually turn L2 off"
        );

        app.settings.memory.days_to_inject = 1;
        let (text, budget) = daily_section(&app, &paths, now_seconds()).expect("one day");
        assert!(text.contains("a highlight"), "{text}");
        assert_eq!(budget, app.settings.memory.daily_tokens);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_elapsed_readout_is_whole_seconds() {
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work/dir"),
            PathBuf::from("/work/dir/config.json"),
        );
        assert_eq!(app.elapsed_seconds(), 0, "no run, no elapsed time");
        app.running = true;
        app.run_started = Some(Instant::now());
        // The status line is what makes the loop repaint while a turn runs, so
        // it is rounded: a tenth of a second would cost ten repaints a second.
        assert_eq!(app.elapsed_seconds(), 0);
        app.run_started = Some(Instant::now() - Duration::from_millis(2500));
        assert_eq!(app.elapsed_seconds(), 2);
    }

    #[test]
    fn the_prompt_says_when_a_panel_owns_the_keyboard() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work/dir"),
            PathBuf::from("/work/dir/config.json"),
        );
        assert!(!app.panel_open());
        let render = |app: &mut App| {
            // Tall enough that the centered settings panel leaves the prompt
            // box visible underneath it.
            let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
            terminal.draw(|frame| ui::render(frame, app)).unwrap();
            let buffer = terminal.backend().buffer();
            buffer
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        let plain = render(&mut app);
        assert!(plain.contains(" prompt "), "plain prompt missing: {plain}");
        assert!(!plain.contains("panel open"));

        // The settings panel routes every keystroke to itself; the box has to
        // stop looking like a prompt that accepts typing.
        app.open_settings();
        assert!(app.panel_open());
        let modal = render(&mut app);
        assert!(
            modal.contains("panel open"),
            "the prompt must say a panel owns the keyboard: {modal}"
        );
    }

    #[test]
    fn renders_title_transcript_and_status() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(70, 18);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new(
            Settings {
                model: "test-model".to_string(),
                ..Settings::default()
            },
            PathBuf::from("/work/dir"),
            PathBuf::from("/work/dir/config.json"),
        );
        app.handle_ui_event(UiEvent::TextDelta("Hello from the model".to_string()));
        app.handle_ui_event(UiEvent::ToolStart {
            id: "call_1".to_string(),
            name: "read".to_string(),
            summary: "read a.txt".to_string(),
            args: "{\"path\":\"a.txt\"}".to_string(),
        });
        app.handle_ui_event(UiEvent::ToolEnd {
            id: "call_1".to_string(),
            ok: true,
            elapsed: 0.1,
            summary: "ok, 3 bytes".to_string(),
            detail: "abc".to_string(),
        });
        app.handle_ui_event(UiEvent::PromptDone(Ok(())));

        terminal.draw(|frame| ui::render(frame, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("wind-pi"), "title missing: {text}");
        assert!(text.contains("test-model"));
        assert!(text.contains("Hello from the model"));
        assert!(text.contains("read a.txt"));
        assert!(text.contains("/work/dir"));
    }

    #[test]
    fn renders_footer_model_cwd_speed_and_context() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(100, 18);
        let mut terminal = Terminal::new(backend).unwrap();
        use wind_pi_base::ai::types::Usage;

        let mut app = App::new(
            Settings {
                model: "footer-model".to_string(),
                context_tokens: Some(1_000),
                ..Settings::default()
            },
            PathBuf::from("/work/dir"),
            PathBuf::from("/work/dir/config.json"),
        );
        app.usage = Usage {
            input: 500,
            output: 20,
            ..Usage::default()
        };
        app.tokens_per_second = Some(42.0);
        terminal.draw(|frame| ui::render(frame, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("footer-model"), "{text}");
        assert!(text.contains("/work/dir"), "{text}");
        assert!(text.contains("42 tok/s"), "{text}");
        assert!(text.contains("ctx 50%/1k"), "{text}");
    }

    #[test]
    fn input_box_shows_the_newest_characters_of_a_long_wide_line() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(30, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work"),
            PathBuf::from("/work/config.json"),
        );
        // 30 wide characters in a box that fits 12 of them: the tail has to
        // scroll into view, or the user cannot see what they are typing.
        app.input
            .set_text("一二三四五六七八九十一二三四五六七八九十一二三四五六七八九十");
        terminal.draw(|frame| ui::render(frame, &mut app)).unwrap();
        // A wide character owns two cells and the second one holds a space, so
        // the cells are joined without them.
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
            .replace(' ', "");
        assert!(text.contains("九十一二三四五六七八九十"), "{text}");
    }

    #[test]
    fn pointer_and_focus_events_do_not_repaint() {
        use crossterm::event::{
            KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
        };

        assert!(repaints(&Event::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::NONE
        ))));
        assert!(!repaints(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            KeyEventKind::Release
        ))));
        // A terminal left in a mouse-reporting mode can deliver motion events
        // by the thousand; none of them may cost a redraw.
        assert!(!repaints(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 3,
            row: 2,
            modifiers: KeyModifiers::NONE,
        })));
        assert!(!repaints(&Event::FocusGained));
        assert!(!repaints(&Event::FocusLost));
    }

    #[test]
    fn renders_the_settings_panel() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(80, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work"),
            PathBuf::from("/work/config.json"),
        );
        app.open_settings();
        terminal.draw(|frame| ui::render(frame, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("settings"));
        assert!(text.contains("API Key"));
        assert!(text.contains("Tab/Shift-Tab group"));
    }

    #[test]
    fn page_up_starts_from_the_bottom() {
        use crate::tui::app::Item;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(50, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work"),
            PathBuf::from("/work/config.json"),
        );
        for index in 0..80 {
            app.items.push(Item::User(format!("message {index:02}")));
        }
        terminal.draw(|frame| ui::render(frame, &mut app)).unwrap();
        let bottom = app.scroll;
        assert!(bottom > 100, "follow mode should pin the bottom");

        app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        terminal.draw(|frame| ui::render(frame, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(!text.contains("message 00"), "scroll jumped to the top");
        assert!(text.contains("message 7"), "expected messages near the end");
        assert_eq!(app.scroll, bottom - 10);
    }

    /// Transcript cells of a freshly drawn frame, plus the app that produced it.
    fn scrolled_app(width: u16, height: u16) -> App {
        use crate::tui::app::Item;

        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work"),
            PathBuf::from("/work/config.json"),
        );
        for index in 0..80 {
            app.items.push(Item::User(format!("message {index:02}")));
        }
        draw(&mut app, width, height);
        app
    }

    fn draw(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| ui::render(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn ctrl_end_resumes_following() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut app = scrolled_app(50, 12);
        app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL));
        assert_eq!(app.scroll, 0);
        assert!(!app.follow);

        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL));
        assert!(app.follow);
        draw(&mut app, 50, 12);
        assert_eq!(app.scroll, scrolled_app(50, 12).scroll);
    }

    /// The transcript rows of a 12-row frame: title, transcript, then prompt.
    const TRANSCRIPT_ROWS: std::ops::Range<u16> = 1..7;

    fn transcript_column(buffer: &ratatui::buffer::Buffer, x: u16) -> String {
        TRANSCRIPT_ROWS
            .map(|y| buffer.cell((x, y)).map(|cell| cell.symbol()).unwrap_or(" "))
            .collect()
    }

    #[test]
    fn draws_a_scrollbar_when_the_transcript_overflows() {
        let mut app = scrolled_app(40, 12);
        let buffer = draw(&mut app, 40, 12);
        // The bar sits in the last column and shows track plus thumb.
        let column = transcript_column(&buffer, 39);
        assert!(column.contains('█'), "no thumb in {column:?}");
        assert!(column.contains('│'), "no track in {column:?}");
    }

    #[test]
    fn hides_the_scrollbar_when_everything_fits() {
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work"),
            PathBuf::from("/work/config.json"),
        );
        app.push_notice("short transcript");
        let buffer = draw(&mut app, 40, 12);
        let column = transcript_column(&buffer, 39);
        assert!(!column.contains('█'), "unexpected scrollbar in {column:?}");
        assert!(!column.contains('│'), "unexpected scrollbar in {column:?}");
    }
    #[test]
    fn scrolling_during_a_run_leaves_the_prompt_usable() {
        use crate::tui::app::Item;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work"),
            PathBuf::from("/work/config.json"),
        );
        for index in 0..80 {
            app.items.push(Item::User(format!("message {index:02}")));
        }
        app.running = true;
        draw(&mut app, 50, 12);

        // Scrolling up while the agent runs used to leave the prompt looking
        // dead: typing went in but nothing moved, and the only way out was
        // quitting. Three things have to hold afterwards.
        app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert!(!app.follow, "scrolling up must stop following");

        // 1. The status line says why the transcript is not moving.
        let text = frame_text(&mut app, 50, 12);
        assert!(text.contains("scrolled"), "{text:?}");

        // 2. Typing still reaches the editor and the prompt is drawn.
        app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        assert_eq!(app.input.text(), "hi");
        let text = frame_text(&mut app, 50, 12);
        assert!(text.contains("hi"), "prompt not drawn: {text:?}");

        // 3. Enter queues the message *and* follows again, so the queue notice
        //    is on screen instead of silently scrolling off the bottom.
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.follow, "sending while scrolled must resume following");
        assert_eq!(app.input.text(), "");
        let text = frame_text(&mut app, 50, 12);
        assert!(
            text.contains("queued"),
            "the queue notice is not visible: {text:?}"
        );
    }

    /// Every cell of a freshly drawn frame, as one string.
    fn frame_text(app: &mut App, width: u16, height: u16) -> String {
        draw(app, width, height)
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }
}
