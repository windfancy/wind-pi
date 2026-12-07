//! Component discovery and execution.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, Store};

use crate::tools::Tool;
use crate::wasm::RiskLevel;
use crate::wasm::Scope;
use crate::wasm::bindings::wt::Plugin;
use crate::wasm::bindings::wt::windtoolkit::wt::types::{
    DetailBody, PromptSection, ToolError, ToolRequest,
};
use crate::wasm::shared::{
    ItemRunner, JOB_RUNNER_CAPABILITY, RunnerEntry, SharedHost,
};
use crate::wasm::state::HostState;
use crate::wasm::tool::{WasmTool, provider_name};

const FUEL: u64 = 10_000_000_000;
const TIMEOUT_MS: u64 = 30_000;

pub struct CallReply {
    pub ok: bool,
    pub summary: String,
    pub detail: Option<Value>,
    pub duration_ms: u64,
}

struct Inner {
    store: Store<HostState>,
    instance: Plugin,
    poisoned: bool,
}

struct PoolState {
    instances: Vec<Inner>,
    created: usize,
}

struct Pool {
    state: Mutex<PoolState>,
    ready: Condvar,
    max: usize,
}

impl Pool {
    fn new(inner: Inner, max: usize) -> Self {
        Self {
            state: Mutex::new(PoolState {
                instances: vec![inner],
                created: 1,
            }),
            ready: Condvar::new(),
            max: max.max(1),
        }
    }
}

pub struct WasmComponent {
    engine: Engine,
    linker: Linker<HostState>,
    component: Component,
    pool: Pool,
    pub component_id: String,
    data_dir: PathBuf,
    scope: Scope,
    shared: Arc<SharedHost>,
    capabilities: HashSet<String>,
    tool_capabilities: HashMap<String, HashSet<String>>,
    pub tools: Vec<WitTool>,
    /// What this component wants added to the system prompt, already rendered.
    /// Read once during discovery: the contract says `prompt-sections` is pure.
    pub prompt_section: Option<String>,
}

/// A tool declaration read from `core.tools()`, before provider-name mapping.
pub struct WitTool {
    pub id: String,
    pub brief: String,
    pub description: String,
    pub schema: String,
    pub risk: RiskLevel,
    /// The component's own answer to "may this run next to other tools?".
    pub concurrency_safe: bool,
}

impl WasmComponent {
    fn load(
        path: &Path,
        engine: &Engine,
        linker: &Linker<HostState>,
        data_dir_base: &Path,
        scope: &Scope,
        runners: &crate::wasm::shared::RunnerRegistry,
    ) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("could not read wasm component {}", path.display()))?;
        assert_no_forbidden_imports(&bytes)?;
        let component = compile_component(engine, path, &bytes)?;

        // First instantiate with a file-derived id to read the manifest. The
        // real id can then become the component's data directory name.
        let probe_id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("component");
        let probe_dir = data_dir_base.join(sanitize_id(probe_id));
        let shared = Arc::new(SharedHost::from_scope(scope).with_runners(runners.clone()));
        let probe = build_inner(
            engine,
            &component,
            linker,
            probe_id,
            &probe_dir,
            scope,
            shared.clone(),
            HashSet::new(),
            HashMap::new(),
        )?;
        let mut store = probe.store;
        let instance = probe.instance;
        let manifest = instance
            .windtoolkit_wt_core()
            .call_describe(&mut store)
            .map_err(|error| anyhow::anyhow!("{}: describe failed: {error}", path.display()))?;
        if !manifest.abi.starts_with("wt@1.") {
            bail!(
                "{}: incompatible abi {} (expected wt@1.x)",
                path.display(),
                manifest.abi
            );
        }
        let capabilities: HashSet<String> = manifest.capabilities.iter().cloned().collect();
        let data_dir = data_dir_base.join(sanitize_id(&manifest.id));
        // Probe with the component-level set first, then rebuild with per-tool
        // sets once the tool list is known.
        let probe = build_inner(
            engine,
            &component,
            linker,
            &manifest.id,
            &data_dir,
            scope,
            shared.clone(),
            capabilities.clone(),
            HashMap::new(),
        )?;
        let mut store = probe.store;
        let instance = probe.instance;
        let tool_specs = instance
            .windtoolkit_wt_core()
            .call_tools(&mut store)
            .map_err(|error| anyhow::anyhow!("{}: tools failed: {error}", path.display()))?;
        let tool_capabilities: HashMap<String, HashSet<String>> = tool_specs
            .iter()
            .map(|tool| {
                (
                    tool.name.clone(),
                    tool.capabilities.iter().cloned().collect(),
                )
            })
            .collect();
        // Sections are part of discovery, like the tool list: a component that
        // cannot produce them loses its instructions, not the whole component.
        let prompt_section = match instance
            .windtoolkit_wt_core()
            .call_prompt_sections(&mut store)
        {
            Ok(sections) => render_prompt_sections(sections),
            Err(error) => {
                eprintln!(
                    "wind-pi: warning: {}: prompt-sections failed: {error}",
                    path.display()
                );
                None
            }
        };
        let inner = build_inner(
            engine,
            &component,
            linker,
            &manifest.id,
            &data_dir,
            scope,
            shared.clone(),
            capabilities.clone(),
            tool_capabilities.clone(),
        )?;
        let Inner {
            store,
            instance,
            poisoned,
        } = inner;

        Ok(Self {
            engine: engine.clone(),
            linker: linker.clone(),
            component,
            pool: Pool::new(Inner {
                store,
                instance,
                poisoned,
            }, pool_size(&manifest.id, &capabilities, scope)),
            component_id: manifest.id.clone(),
            data_dir,
            scope: scope.clone(),
            shared,
            capabilities,
            tool_capabilities,
            tools: tool_specs
                .into_iter()
                .map(|tool| WitTool {
                    id: tool.name,
                    brief: tool.brief,
                    description: tool.description,
                    schema: tool.input_schema,
                    risk: RiskLevel::from_wit(tool.risk),
                    concurrency_safe: tool.concurrency_safe,
                })
                .collect(),
            prompt_section,
        })
    }

    /// Calls one tool synchronously. The caller runs this on a blocking thread.
    pub fn call(&self, tool_id: &str, args_json: &str) -> Result<CallReply> {
        let mut inner = self.acquire()?;
        let Inner {
            store,
            instance,
            poisoned,
        } = &mut inner;
        store
            .set_fuel(FUEL)
            .map_err(|error| anyhow::anyhow!("could not reset wasm fuel: {error}"))?;
        store.set_epoch_deadline((TIMEOUT_MS / 100).max(1));

        let request = ToolRequest {
            tool: tool_id.to_string(),
            args: args_json.to_string(),
        };
        store.data_mut().current_tool = Some(tool_id.to_string());
        let result = instance
            .windtoolkit_wt_core()
            .call_call(&mut *store, &request);
        store.data_mut().current_tool = None;
        if result.is_err() {
            *poisoned = true;
        }
        self.release(inner);
        match result {
            Ok(Ok(reply)) => Ok(CallReply {
                ok: reply.ok,
                summary: reply.summary,
                detail: reply.detail.map(detail_json),
                duration_ms: reply.duration_ms,
            }),
            Ok(Err(error)) => Err(anyhow::anyhow!(tool_error_text(error))),
            Err(trap) => Err(anyhow::anyhow!("wasm trap: {trap}")),
        }
    }

    /// Asks the component what this exact call risks.
    ///
    /// The contract requires this before every approval decision, because the
    /// static tier only describes the tool: `scan.sqlmap` with `os_sh: true`
    /// is not the same action as a boolean probe. A component that fails here
    /// falls back to the static tier at the call site: `risk-for` is declared
    /// pure, so a failure is a plugin bug, not a reason to block the tool.
    pub fn risk_for(&self, tool_id: &str, args_json: &str) -> Result<RiskLevel> {
        let mut inner = self.acquire()?;
        let Inner {
            store,
            instance,
            poisoned,
        } = &mut inner;
        store
            .set_fuel(FUEL)
            .map_err(|error| anyhow::anyhow!("could not reset wasm fuel: {error}"))?;
        store.set_epoch_deadline((TIMEOUT_MS / 100).max(1));
        let result = instance
            .windtoolkit_wt_core()
            .call_risk_for(&mut *store, tool_id, args_json);
        if result.is_err() {
            *poisoned = true;
        }
        self.release(inner);
        result
            .map(RiskLevel::from_wit)
            .map_err(|trap| anyhow::anyhow!("wasm trap in risk-for: {trap}"))
    }

    fn new_inner(&self) -> Result<Inner> {
        build_inner(
            &self.engine,
            &self.component,
            &self.linker,
            &self.component_id,
            &self.data_dir,
            &self.scope,
            self.shared.clone(),
            self.capabilities.clone(),
            self.tool_capabilities.clone(),
        )
    }

    fn acquire(&self) -> Result<Inner> {
        let mut state = self
            .pool
            .state
            .lock()
            .map_err(|_| anyhow::anyhow!("wasm pool mutex poisoned"))?;
        loop {
            if let Some(inner) = state.instances.pop() {
                if inner.poisoned {
                    state.created = state.created.saturating_sub(1);
                    drop(inner);
                    continue;
                }
                return Ok(inner);
            }
            if state.created < self.pool.max {
                state.created += 1;
                drop(state);
                return match self.new_inner() {
                    Ok(inner) => Ok(inner),
                    Err(error) => {
                        if let Ok(mut state) = self.pool.state.lock() {
                            state.created = state.created.saturating_sub(1);
                        }
                        self.pool.ready.notify_one();
                        Err(error)
                    }
                };
            }
            state = self
                .pool
                .ready
                .wait(state)
                .map_err(|_| anyhow::anyhow!("wasm pool mutex poisoned"))?;
        }
    }

    fn release(&self, inner: Inner) {
        if let Ok(mut state) = self.pool.state.lock() {
            state.instances.push(inner);
            self.pool.ready.notify_one();
        }
    }

    /// How many instances this component may run side by side.
    pub fn pool_max(&self) -> usize {
        self.pool.max
    }
}

/// Routes batch items into one component tool.
///
/// The host calls this from a worker thread with no knowledge of the payload:
/// the item JSON is passed through as the tool's arguments and the reply is
/// flattened to JSON for the findings list.
struct ComponentRunner {
    component: Arc<WasmComponent>,
    tool_id: String,
}

impl ItemRunner for ComponentRunner {
    fn component_id(&self) -> &str {
        &self.component.component_id
    }

    fn tool_id(&self) -> &str {
        &self.tool_id
    }

    fn run(&self, item: &Value) -> Result<Value, String> {
        self.component
            .shared
            .runners
            .run_guarded(|| {
                let reply = self
                    .component
                    .call(&self.tool_id, &item.to_string())
                    .map_err(|error| format!("{error:#}"))?;
                let value = json!({
                    "ok": reply.ok,
                    "summary": reply.summary,
                    "detail": reply.detail,
                    "duration_ms": reply.duration_ms,
                });
                if reply.ok {
                    Ok(value)
                } else {
                    Err(reply.summary)
                }
            })
    }
}

fn pool_size(component_id: &str, capabilities: &HashSet<String>, scope: &Scope) -> usize {
    if let Some(limit) = scope.component_limits.get(component_id) {
        return limit.instances.max(1);
    }
    if capabilities.contains("session")
        || capabilities.contains("store")
        || capabilities.contains("kv")
    {
        return 1;
    }
    std::thread::available_parallelism()
        .map(|count| count.get().min(4))
        .unwrap_or(1)
}

#[allow(clippy::too_many_arguments)]
fn build_inner(
    engine: &Engine,
    component: &Component,
    linker: &Linker<HostState>,
    component_id: &str,
    data_dir: &Path,
    scope: &Scope,
    shared: Arc<SharedHost>,
    capabilities: HashSet<String>,
    tool_capabilities: HashMap<String, HashSet<String>>,
) -> Result<Inner> {
    let state = HostState::new(
        component_id.to_string(),
        data_dir.to_path_buf(),
        scope.clone(),
        capabilities,
        tool_capabilities,
        shared,
    );
    let mut store = Store::new(engine, state);
    store.limiter(|state| &mut state.limits);
    store
        .set_fuel(FUEL)
        .map_err(|error| anyhow::anyhow!("could not set wasm fuel: {error}"))?;
    store.set_epoch_deadline((TIMEOUT_MS / 100).max(1));
    let instance = Plugin::instantiate(&mut store, component, linker)
        .map_err(|error| anyhow::anyhow!("could not instantiate wasm component: {error}"))?;
    Ok(Inner {
        store,
        instance,
        poisoned: false,
    })
}

fn detail_json(body: DetailBody) -> Value {
    match body {
        DetailBody::Text(text) => json!({ "kind": "text", "value": text }),
        DetailBody::Json(text) => {
            let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
            json!({ "kind": "json", "value": parsed })
        }
        DetailBody::FileRef(file) => json!({
            "kind": "file_ref",
            "value": { "path": file.path, "mime": file.mime, "bytes": file.bytes },
        }),
    }
}

/// One `<component_instructions>` block, or `None` when nothing was declared.
///
/// Sections are ordered by the component's own `order` so two sections of one
/// component cannot disagree between runs; the title becomes a heading because
/// the model reads this as prose, not as JSON.
fn render_prompt_sections(mut sections: Vec<PromptSection>) -> Option<String> {
    if sections.is_empty() {
        return None;
    }
    sections.sort_by_key(|section| section.order);
    let mut text = String::from("<component_instructions>\n");
    for section in sections {
        let body = section.body.trim();
        if body.is_empty() {
            continue;
        }
        text.push_str(&format!("## {}\n{body}\n", section.title.trim()));
    }
    text.push_str("</component_instructions>");
    Some(text)
}

fn tool_error_text(error: ToolError) -> String {
    match error {
        ToolError::InvalidArgs(message) => format!("invalid arguments: {message}"),
        ToolError::PermissionDenied(message) => format!("permission denied: {message}"),
        ToolError::Timeout => "wasm tool timed out".to_string(),
        ToolError::Runtime(message) => format!("runtime error: {message}"),
    }
}

fn assert_no_forbidden_imports(bytes: &[u8]) -> Result<()> {
    for payload in wasmparser::Parser::new(0).parse_all(bytes) {
        let payload = payload.context("could not parse wasm component")?;
        if let wasmparser::Payload::ComponentImportSection(section) = payload {
            for item in section {
                let item = item.context("could not parse wasm import")?;
                let name = item.name.0;
                if name.starts_with("wasi:sockets") || name.starts_with("wasi:filesystem") {
                    bail!("component imports {name}; file and socket capabilities are not allowed");
                }
            }
        }
    }
    Ok(())
}

fn sanitize_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Loads components from one directory.
pub fn load_components(
    dir: &Path,
    data_dir: PathBuf,
    scope: &Scope,
) -> Vec<Box<dyn Tool>> {
    load_components_many(&[dir.to_path_buf()], data_dir, scope)
}

/// One loaded component, as reported to `/components`.
#[derive(Debug, Clone)]
pub struct ComponentReport {
    pub id: String,
    pub path: String,
    pub tools: Vec<ComponentToolReport>,
    /// What this component adds to the system prompt, if anything.
    pub prompt_section: Option<String>,
    /// Tools that were not registered, and why (`/components` shows this).
    pub warnings: Vec<String>,
}

/// One tool a component exports.
#[derive(Debug, Clone)]
pub struct ComponentToolReport {
    pub name: String,
    pub risk: RiskLevel,
}

/// Loads components from several directories, deduplicating by tool name.
///
/// Directories are searched in order; an unreadable directory is skipped with a
/// warning. One broken plugin must not prevent wind-pi from starting.
pub fn load_components_many(
    dirs: &[PathBuf],
    data_dir: PathBuf,
    scope: &Scope,
) -> Vec<Box<dyn Tool>> {
    load_components_many_with_report(dirs, data_dir, scope).0
}

/// Like `load_components_many`, and also returns what each component provides.
pub fn load_components_many_with_report(
    dirs: &[PathBuf],
    data_dir: PathBuf,
    scope: &Scope,
) -> (Vec<Box<dyn Tool>>, Vec<ComponentReport>) {
    let dirs: Vec<&PathBuf> = dirs.iter().filter(|dir| dir.is_dir()).collect();
    if dirs.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let engine = match build_engine() {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("wind-pi: warning: could not create wasm engine: {error:#}");
            return (Vec::new(), Vec::new());
        }
    };
    let engine = Arc::new(engine);
    start_epoch_ticker(engine.clone());
    let linker = match build_linker(&engine) {
        Ok(linker) => linker,
        Err(error) => {
            eprintln!("wind-pi: warning: could not create wasm linker: {error:#}");
            return (Vec::new(), Vec::new());
        }
    };

    let mut paths: Vec<PathBuf> = Vec::new();
    for dir in &dirs {
        match std::fs::read_dir(dir) {
            Ok(entries) => paths.extend(
                entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.extension().and_then(|ext| ext.to_str()) == Some("wasm")
                    }),
            ),
            Err(error) => eprintln!(
                "wind-pi: warning: could not read component directory {}: {error}",
                dir.display()
            ),
        }
    }
    paths.sort();
    paths.dedup();

    let mut names = HashSet::new();
    let mut tools: Vec<Box<dyn Tool>> = Vec::new();
    let mut reports: Vec<ComponentReport> = Vec::new();
    // One runner namespace for the whole load set: a brain component can
    // submit work to a runner exported by a different component.
    let runners = crate::wasm::shared::RunnerRegistry::default();
    for path in paths {
        let component = match WasmComponent::load(&path, &engine, &linker, &data_dir, scope, &runners) {
            Ok(component) => Arc::new(component),
            Err(error) => {
                eprintln!("wind-pi: warning: skipping {}: {error:#}", path.display());
                continue;
            }
        };
        let mut reported = Vec::new();
        // Register batch item handlers before exposing the tools, so a component
        // may hand work to any runner the registry already knows about.
        for tool in &component.tools {
            let is_runner = component
                .tool_capabilities
                .get(&tool.id)
                .is_some_and(|set| set.contains(JOB_RUNNER_CAPABILITY));
            if !is_runner {
                continue;
            }
            let name = format!("{}::{}", component.component_id, tool.id);
            component.shared.runners.register(
                name,
                Arc::new(RunnerEntry {
                    runner: Arc::new(ComponentRunner {
                        component: component.clone(),
                        tool_id: tool.id.clone(),
                    }),
                    pool_max: component.pool_max(),
                }),
            );
        }
        let mut dropped: Vec<String> = Vec::new();
        for tool in &component.tools {
            // A capability the host does not implement is a contract mismatch, not
            // a permission problem: registering the tool would only fail later
            // with "denied", which reads like the user's fault.
            let unsupported: Vec<&str> = component
                .tool_capabilities
                .get(&tool.id)
                .map(|set| {
                    set.iter()
                        .map(String::as_str)
                        .filter(|capability| !crate::wasm::state::CAPABILITIES.contains(capability))
                        .collect()
                })
                .unwrap_or_default();
            if !unsupported.is_empty() {
                dropped.push(format!(
                    "{} needs capabilities this host does not provide: {}",
                    tool.id,
                    unsupported.join(", ")
                ));
                continue;
            }
            let name = provider_name(&tool.id);
            if !names.insert(name.clone()) {
                eprintln!(
                    "wind-pi: warning: skipping {}.{}: duplicate tool name {}",
                    component.component_id, tool.id, name
                );
                continue;
            }
            reported.push(ComponentToolReport {
                name: name.clone(),
                risk: tool.risk,
            });
            tools.push(Box::new(WasmTool::new(
                name,
                tool.id.clone(),
                tool.brief.clone(),
                tool.description.clone(),
                tool.schema.clone(),
                tool.risk,
                tool.concurrency_safe,
                component.clone(),
            )));
        }
        for warning in &dropped {
            eprintln!(
                "wind-pi: warning: {}: {warning}",
                component.component_id
            );
        }
        reports.push(ComponentReport {
            id: component.component_id.clone(),
            path: path.display().to_string(),
            tools: reported,
            prompt_section: component.prompt_section.clone(),
            warnings: dropped,
        });
    }
    (tools, reports)
}

fn build_engine() -> Result<Engine> {
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.consume_fuel(true);
    config.epoch_interruption(true);
    Engine::new(&config)
        .map_err(|error| anyhow::anyhow!("could not create wasm engine: {error}"))
}

/// Compiles a component, reusing a serialized artifact when one is on disk.
///
/// `Component::new` runs Cranelift on every start, which is most of the startup
/// cost when several components are installed. The precompiled bytes are keyed
/// by the file's own hash, so an upgraded component misses the cache instead of
/// loading stale code; a cache that cannot be read or written only costs time.
fn compile_component(engine: &Engine, path: &Path, bytes: &[u8]) -> Result<Component> {
    let cache = component_cache_path(bytes);
    if let Some(cache) = &cache
        && let Some(component) = read_compiled(engine, cache)
    {
        return Ok(component);
    }
    let component = Component::new(engine, bytes).map_err(|error| {
        anyhow::anyhow!("could not compile wasm component {}: {error}", path.display())
    })?;
    if let Some(cache) = &cache {
        write_compiled(engine, cache, bytes);
    }
    Ok(component)
}

/// The cache file for these bytes, or `None` when there is nowhere to put it.
fn component_cache_path(bytes: &[u8]) -> Option<PathBuf> {
    use sha2::{Digest, Sha256};
    let dir = crate::settings::Settings::default_path()
        .parent()
        .map(|parent| parent.join("wasmtime-cache"))?;
    let digest = Sha256::digest(bytes);
    let key = hex::encode(&digest[..16]);
    Some(dir.join(format!("{key}.cwasm")))
}

fn read_compiled(engine: &Engine, path: &Path) -> Option<Component> {
    let bytes = std::fs::read(path).ok()?;
    // Safe because the artifact was produced by this engine's precompiler from
    // the same component bytes; a mismatch (newer wasmtime, different target)
    // fails to deserialize and falls back to compiling.
    unsafe { Component::deserialize(engine, bytes).ok() }
}

fn write_compiled(engine: &Engine, path: &Path, bytes: &[u8]) {
    let Ok(compiled) = engine.precompile_component(bytes) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    // Write beside the target, then rename: a killed process must not leave a
    // half-written artifact that a later start would trust.
    let temp = path.with_extension(format!("cwasm.{}", std::process::id()));
    if std::fs::write(&temp, compiled).is_ok() && std::fs::rename(&temp, path).is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

fn build_linker(engine: &Engine) -> Result<Linker<HostState>> {
    use wasmtime::component::HasSelf;

    let mut linker: Linker<HostState> = Linker::new(engine);
    crate::wasm::bindings::wt::windtoolkit::wt::host::add_to_linker::<HostState, HasSelf<HostState>>(
        &mut linker,
        |state| state,
    )
    .map_err(|error| anyhow::anyhow!("could not register host interface: {error}"))?;

    use crate::wasm::bindings::wasi_bindings::wasi;
    macro_rules! add {
        ($($module:ident)::+) => {
            wasi::$($module)::+::add_to_linker::<HostState, HasSelf<HostState>>(
                &mut linker,
                |state| state,
            )
            .map_err(|error| anyhow::anyhow!("could not register {}: {error}", stringify!($($module)::+)))?;
        };
    }
    add!(clocks::monotonic_clock);
    add!(clocks::wall_clock);
    add!(io::error);
    add!(io::poll);
    add!(io::streams);
    // 密码学安全随机：getrandom / SSH 临时密钥等需要 wasi:random/random。
    add!(random::random);
    add!(random::insecure_seed);
    add!(cli::environment);
    add!(cli::exit);
    add!(cli::stdin);
    add!(cli::stdout);
    add!(cli::stderr);
    add!(cli::terminal_input);
    add!(cli::terminal_output);
    add!(cli::terminal_stdin);
    add!(cli::terminal_stdout);
    add!(cli::terminal_stderr);
    Ok(linker)
}

fn start_epoch_ticker(engine: Arc<Engine>) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(100));
        engine.increment_epoch();
    });
}

#[cfg(test)]
mod tests {
    use super::render_prompt_sections;
    use crate::wasm::bindings::wt::windtoolkit::wt::types::PromptSection;

    fn section(title: &str, body: &str, order: u32) -> PromptSection {
        PromptSection {
            title: title.to_string(),
            body: body.to_string(),
            order,
        }
    }

    #[test]
    fn no_sections_injects_nothing() {
        assert!(render_prompt_sections(Vec::new()).is_none());
    }

    #[test]
    fn sections_are_ordered_by_the_component_and_skip_empty_bodies() {
        let rendered = render_prompt_sections(vec![
            section("second", "later", 20),
            section("blank", "   ", 10),
            section("first", "earlier", 5),
        ])
        .expect("sections render");

        assert_eq!(
            rendered,
            "<component_instructions>\n## first\nearlier\n## second\nlater\n</component_instructions>"
        );
    }
}
