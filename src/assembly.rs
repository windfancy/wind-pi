//! Assembles one run: the single place that turns configuration into tools.
//!
//! `cli.rs` used to nest the switches inline (`--no-tools`, `--no-builtin-tools`,
//! `--no-components`, `--no-mcp`, then `--tools`), which meant every new source
//! of tools — a hot-reload watcher, another component kind — required editing
//! the dispatcher. The switches live here, and `cli.rs` only asks for the
//! result.
//!
//! This module is what `tests/architecture.rs` asserts is the only caller of
//! `ToolRegistry::coding_agent`, `wasm::load_components_*` and `mcp::load`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::agent::planner::{self, Planner};
use crate::ai::types::{Message, now_millis};
use crate::config::{Config, SessionChoice, StoreChoice};
use crate::mcp::ServerReport;
use crate::memory::Memory;
use crate::prompt::{build_system_prompt, load_context_files};
use crate::resources::Resources;
use crate::session::{JsonlStore, SessionManager, SessionStore, SqliteStore};
use crate::settings::Settings;
use crate::tools::{ToolRegistry, ToolSelection};
use crate::wasm::ComponentReport;

/// Everything one run needs from the tool side.
pub struct Tools {
    pub registry: ToolRegistry,
    pub components: Vec<ComponentReport>,
    pub servers: Vec<ServerReport>,
    /// Lines the caller prints as warnings (they are not fatal).
    pub warnings: Vec<String>,
}

/// Builds the tool registry from the built-ins, the WASM components and the
/// configured MCP servers, then applies the `--tools` selection.
pub async fn build_tools(settings: &Settings, config: &Config, trusted: bool) -> Result<Tools> {
    let mut warnings = Vec::new();
    let registry = if config.no_tools || config.no_builtin_tools {
        ToolRegistry::new(Vec::new())
    } else {
        ToolRegistry::coding_agent()
    };

    // Startup never loads external plugins. `/plusin load <dir>` is the only
    // way to compile and register a WASM component in this session.
    let components = Vec::new();
    let mut registry = registry.with_risk_limit(config.allow_risk);

    let mut servers = Vec::new();
    if !config.no_tools && !config.no_mcp {
        let loaded =
            crate::mcp::load(&config.cwd, &config_directory(), trusted).await;
        warnings.extend(loaded.warnings);
        servers = loaded.servers;
        registry.extend(loaded.tools);
    }

    // A `tool=wasm:<path>` plugin contributes tools the same way an MCP server
    // does: the registry sees plain `Tool`s, the gate keeps every decision.
    if !config.no_tools
        && let Some(path) = settings
            .faces
            .as_ref()
            .and_then(|faces| faces.get("tool"))
            .and_then(|spec| spec.strip_prefix("wasm:"))
    {
        match wind_pi_host::wasm::faces::load_tool_port(std::path::Path::new(path)) {
            Ok(port) => registry.extend(
                wind_pi_base::tools::port::PortTool::all(port)
                    .into_iter()
                    .map(|tool| Box::new(tool) as Box<dyn wind_pi_base::tools::Tool>)
                    .collect(),
            ),
            Err(error) => warnings.push(format!("tool: {error}")),
        }
    }

    if !config.no_tools && !config.tools.is_empty() {
        let (selected, selection_warnings) = registry.select(&normalized_selection(&config.tools))?;
        warnings.extend(selection_warnings);
        registry = selected;
    }

    Ok(Tools {
        registry,
        components,
        servers,
        warnings,
    })
}

/// Everything one run needs, built in one place.
///
/// `cli.rs` used to build the store, session, tools, provider, resources,
/// memory and the initial prompt inline. The order matters (the prompt needs
/// the tools, the planner needs the session), so it lives here and the modes
/// only receive the result.
pub struct Assembled {
    pub store: Arc<dyn SessionStore>,
    /// Typed plugin faces; built-ins and external plugins resolve the same way.
    pub faces: Arc<wind_pi_kern::Registry>,
    pub session: Option<SessionManager>,
    pub tools: Arc<ToolRegistry>,
    /// Explicit-load plugin manager; empty until the user runs `/plusin load`.
    pub plugins: Arc<crate::wasm::PluginManager>,
    pub provider: Arc<crate::ai::AnyProvider>,
    pub resources: Resources,
    pub memory: Memory,
    pub mcp: Vec<ServerReport>,
    pub components: Vec<ComponentReport>,
    /// Warnings the caller prints (a fresh database beside old JSONL files).
    pub notices: Vec<String>,
    pub system_prompt: String,
    pub messages: Vec<Message>,
}

/// Builds the whole run: backend, session, tools, provider, resources, memory,
/// and the system prompt the first request will carry.
pub async fn assemble(
    config: &Config,
    settings: &Settings,
    trusted: bool,
) -> Result<Assembled> {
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
    // A `store=wasm:<path>` plugin backs real sessions: load it once here so
    // the session manager and the registry share one instance.
    let preloaded_store = settings
        .faces
        .as_ref()
        .and_then(|faces| faces.get("store"))
        .and_then(|spec| spec.strip_prefix("wasm:"))
        .map(|path| {
            wind_pi_host::wasm::faces::load_store_port(std::path::Path::new(path))
        })
        .transpose()?;
    let store: Arc<dyn SessionStore> = match &preloaded_store {
        Some(port) => Arc::new(crate::store_bridge::PortSessionStore::new(port.clone())),
        None => session_store(config, &sessions_dir)?,
    };
    let mut notices: Vec<String> = (legacy_sessions > 0)
        .then(|| {
            format!(
                "{legacy_sessions} JSONL session(s) in {} are not in the database; \
                 run `wind-pi sessions import` to copy them",
                sessions_dir.display()
            )
        })
        .into_iter()
        .collect();
    for notice in &notices {
        eprintln!("wind-pi: warning: {notice}");
    }

    let mut session = open_session(config, &sessions_dir, store.clone())?;
    if let Some(name) = &config.session_name
        && let Some(session) = &mut session
    {
        session.set_name(name)?;
    }

    let built = build_tools(settings, config, trusted).await?;
    for warning in &built.warnings {
        eprintln!("wind-pi: warning: {warning}");
    }
    let mcp = built.servers;
    let components = built.components;
    let tools = Arc::new(built.registry);
    let plugins = Arc::new(wind_pi_host::assembly::plugin_manager(
        config,
        trusted,
        tools.clone(),
    )?);
    let provider = Arc::new(build_provider(settings, config)?);
    let built_faces = crate::plugin_assembly::build_registry_with(
        settings,
        store.clone(),
        provider.clone(),
        settings.to_model(),
        preloaded_store,
    );
    let faces = Arc::new(built_faces.registry);
    notices.extend(built_faces.warnings);
    // Install the renderer set before the interface draws anything: a
    // `faces: {renderer: ...}` entry then outranks the built-ins.
    if !wind_pi_ui::renderers::install(wind_pi_ui::renderers::with_faces(&faces)) {
        notices.push("renderer: installed after the first frame; built-ins stay".to_string());
    }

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
        system_prompt.push_str("\n\n");
        system_prompt.push_str(extra);
    }
    // Planning runs once per session: a plan already in the entries (after
    // `--resume`) is reused rather than regenerated, and a planner failure
    // falls back to `static` instead of failing the run.
    if config.planner == Planner::Recursive
        && session.as_ref().and_then(SessionManager::plan).is_none()
        && let Some(objective) = config.prompt.clone()
    {
        let model = settings.to_model();
        let generated = match crate::plugin_assembly::plan_via_face(faces.as_ref(), &objective).await {
            Some(port_result) => port_result
                .and_then(|text| planner::parse_plan(&text, &objective).map_err(|e| format!("{e:#}"))),
            None => planner::generate(provider.as_ref(), &model, &objective)
                .await
                .map_err(|e| format!("{e:#}")),
        };
        match generated {
            Ok(plan) => {
                if let Some(session) = &mut session {
                    session.start_plan(&plan)?;
                }
                system_prompt.push_str("\n\n");
                system_prompt.push_str(&planner::outline(&plan));
            }
            Err(error) => eprintln!(
                "wind-pi: warning: planning failed ({error:#}); continuing without a plan"
            ),
        }
    } else if let Some(plan) = session.as_ref().and_then(SessionManager::plan) {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(&planner::outline(&plan));
    }

    let resources = Resources::load(&crate::resources::LoadOptions::from_config(config, trusted));
    // Memory is opt-in: an unasked-for store would add prompt tokens on every
    // request, and a wrong fact is worse than a missing one.
    let memory = if config.memory {
        Memory::load(crate::memory::MemoryPaths::for_cwd(&config.cwd))
    } else {
        Memory::disabled()
    };
    crate::context::append_system_sections(
        &mut system_prompt,
        &resources,
        &tools,
        &memory,
        settings.memory.inject_chars,
        config.prompt.as_deref(),
        settings.context_budget(),
    );
    if let Some(session) = &mut session
        && session.system_prompt().is_none()
    {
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

    Ok(Assembled {
        store,
        faces,
        session,
        tools,
        plugins,
        provider,
        resources,
        memory,
        mcp,
        components,
        notices,
        system_prompt,
        messages,
    })
}

/// Prints the fork notice a write raced another instance into.
pub(crate) fn report_fork(manager: &mut SessionManager) {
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

/// Falls back to `<cwd>/.wind-pi/sessions` when the configured directory cannot
/// be written (a blocked home directory looks writable until the first write).
pub(crate) fn writable_sessions_dir(
    preferred: std::path::PathBuf,
    cwd: &Path,
) -> std::path::PathBuf {
    let probe = |dir: &Path| {
        std::fs::create_dir_all(dir).is_ok()
            && std::fs::write(dir.join(format!(".write-probe-{}", std::process::id())), b"")
                .map(|()| {
                    let _ = std::fs::remove_file(
                        dir.join(format!(".write-probe-{}", std::process::id())),
                    );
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
pub(crate) fn session_store(
    config: &Config,
    sessions_dir: &Path,
) -> Result<Arc<dyn SessionStore>> {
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
            Some(id) => open_shared_session(&store, &id, &config.cwd).map(Some),
            None => SessionManager::create_with(store, &config.cwd, None).map(Some),
        },
        SessionChoice::Open(reference) => {
            let id = store.find(&cwd, reference)?;
            open_shared_session(&store, &id, &config.cwd).map(Some)
        }
    }
}

/// Opens a session that another instance may have announced it holds.
///
/// Asking the holder first is what keeps two instances from silently editing
/// one session. A refusal or a missed answer falls back to a fork, matching the
/// automatic fork a diverged write already triggers.
fn open_shared_session(
    store: &Arc<dyn SessionStore>,
    id: &str,
    cwd: &Path,
) -> Result<SessionManager> {
    let id = id.to_string();
    let manager = SessionManager::open_with(store.clone(), &id)?;
    if let Some(requester) = store.instance_id().as_deref()
        && let Some(holder) = store.session_holder(&id)?
        && holder != requester
    {
        let Some(request) = store.request_takeover(&id, requester)? else {
            manager.announce()?;
            return Ok(manager);
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match store.takeover_answer(request.seq)? {
                Some(true) => break,
                Some(false) => {
                    eprintln!(
                        "wind-pi: instance {} refused the takeover; continuing on a fork",
                        request.holder
                    );
                    let forked = manager.fork_to(store.clone(), cwd)?;
                    forked.announce()?;
                    return Ok(forked);
                }
                None if Instant::now() >= deadline => {
                    eprintln!(
                        "wind-pi: no answer from instance {}; continuing on a fork",
                        request.holder
                    );
                    let forked = manager.fork_to(store.clone(), cwd)?;
                    forked.announce()?;
                    return Ok(forked);
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }
    manager.announce()?;
    Ok(manager)
}

/// Builds the provider selected by the settings.
///
/// The refresh hook belongs here rather than at the call site: a key from
/// `api_key_command` is the one credential that can be fetched again, so an
/// expired token no longer needs a restart.
pub fn build_provider(settings: &Settings, config: &Config) -> Result<crate::ai::AnyProvider> {
    Ok(crate::ai::AnyProvider::for_model(
        settings.provider.as_deref(),
        &settings.base_url,
        &settings.model,
    )?
    .with_refresh(settings.key_refresh(&config.cwd)))
}

pub use wind_pi_host::assembly::{component_dirs, load_components, report_dir};

/// The directory holding the config file, with `components/` beside it.
fn config_directory() -> PathBuf {
    Settings::default_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Component ids are exposed under provider-safe names, so plain tool names
/// accept either form. Patterns keep their wildcards untouched.
fn normalized_selection(selection: &ToolSelection) -> ToolSelection {
    fn pattern(name: &str) -> String {
        if name.contains(['*', '?']) {
            name.to_string()
        } else {
            crate::wasm::provider_name(name)
        }
    }
    ToolSelection {
        plain: selection.plain.iter().map(|name| pattern(name)).collect(),
        add: selection.add.iter().map(|name| pattern(name)).collect(),
        remove: selection.remove.iter().map(|name| pattern(name)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
