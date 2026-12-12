//! State shared by every component instance in one pool.
//!
//! Sockets, jobs, and wordlist cursors must survive an instance being
//! recycled, so they live outside `HostState` and are guarded by mutexes.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::ThreadId;

use serde_json::Value;

use crate::wasm::Scope;
use crate::wasm::jobs::JobManager;
use crate::wasm::net::StreamTable;
use crate::wasm::proxy::ProxyConfig;
use crate::wasm::wordlist::WordlistTable;

/// Capability string a component puts on a tool to say "the host may call this
/// tool once per batch item".
///
/// The host learns nothing about the work itself: it hands over one item and
/// takes back a JSON value. Protocol semantics stay in the component.
pub const JOB_RUNNER_CAPABILITY: &str = "job-runner";

/// One item handler exported by a component.
///
/// The host only schedules (queue, concurrency, rate gate, retries, circuit
/// breaker, checkpoints); it never inspects what the item means.
pub trait ItemRunner: Send + Sync {
    fn component_id(&self) -> &str;
    fn tool_id(&self) -> &str;
    fn run(&self, item: &Value) -> Result<Value, String>;
}

pub struct RunnerEntry {
    pub runner: std::sync::Arc<dyn ItemRunner>,
    /// Instance pool size of the owning component: a single-instance component
    /// cannot serve its own job without stalling on itself.
    pub pool_max: usize,
}

/// Registry of component-provided batch item handlers.
///
/// Clones share the same underlying tables, so a runner registered by one
/// component is visible to jobs submitted from another component. Each
/// component still has its own `SharedHost` (streams/jobs/kv stay isolated);
/// only the runner namespace is process-wide.
#[derive(Default, Clone)]
pub struct RunnerRegistry {
    entries: std::sync::Arc<Mutex<HashMap<String, std::sync::Arc<RunnerEntry>>>>,
    /// Worker threads currently inside `ItemRunner::run`.
    active: std::sync::Arc<Mutex<HashSet<ThreadId>>>,
}

impl RunnerRegistry {
    pub fn register(&self, name: String, entry: std::sync::Arc<RunnerEntry>) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.insert(name, entry);
        }
    }

    /// Drops runners owned by one component when that plugin is unloaded.
    pub fn remove_component(&self, component_id: &str) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.retain(|_, entry| entry.runner.component_id() != component_id);
        }
    }

    /// Resolves a runner by full name (`component::tool`), bare tool id, or
    /// bare component id. Ambiguous names fail with the candidates listed.
    pub fn resolve(&self, name: &str) -> Result<std::sync::Arc<RunnerEntry>, String> {
        let entries = self
            .entries
            .lock()
            .map_err(|_| "runner registry poisoned".to_string())?;
        if let Some(entry) = entries.get(name) {
            return Ok(entry.clone());
        }
        let by_tool: Vec<&std::sync::Arc<RunnerEntry>> = entries
            .iter()
            .filter(|(_, entry)| entry.runner.tool_id() == name)
            .map(|(_, entry)| entry)
            .collect();
        if by_tool.len() == 1 {
            return Ok(by_tool[0].clone());
        }
        if by_tool.len() > 1 {
            let mut names: Vec<String> = entries
                .iter()
                .filter(|(_, entry)| entry.runner.tool_id() == name)
                .map(|(key, _)| key.clone())
                .collect();
            names.sort();
            return Err(format!(
                "ambiguous runner {name}; use one of: {}",
                names.join(", ")
            ));
        }
        let by_component: Vec<&std::sync::Arc<RunnerEntry>> = entries
            .iter()
            .filter(|(_, entry)| entry.runner.component_id() == name)
            .map(|(_, entry)| entry)
            .collect();
        if by_component.len() == 1 {
            return Ok(by_component[0].clone());
        }
        if by_component.len() > 1 {
            return Err(format!(
                "component {name} exports several runners; name one by tool id"
            ));
        }
        let mut available: Vec<String> = entries.keys().cloned().collect();
        available.sort();
        if available.is_empty() {
            return Err(format!(
                "unknown runner {name}; no component registered a job-runner"
            ));
        }
        Err(format!(
            "unknown runner {name}; available: {}",
            available.join(", ")
        ))
    }

    /// Marks the current thread as running a batch item for the duration of `f`.
    ///
    /// A runner must not start another plugin job: the worker would wait for an
    /// instance that its own caller is holding.
    pub fn run_guarded<T>(&self, f: impl FnOnce() -> T) -> T {
        let _guard = RunnerGuard::enter(self);
        f()
    }

    pub fn in_runner_context(&self) -> bool {
        let thread = std::thread::current().id();
        self.active
            .lock()
            .is_ok_and(|active| active.contains(&thread))
    }
}

struct RunnerGuard<'a> {
    registry: &'a RunnerRegistry,
    thread: ThreadId,
    entered: bool,
}

impl<'a> RunnerGuard<'a> {
    fn enter(registry: &'a RunnerRegistry) -> Self {
        let thread = std::thread::current().id();
        let entered = registry
            .active
            .lock()
            .map(|mut active| active.insert(thread))
            .unwrap_or(false);
        Self {
            registry,
            thread,
            entered,
        }
    }
}

impl Drop for RunnerGuard<'_> {
    fn drop(&mut self) {
        if !self.entered {
            return;
        }
        if let Ok(mut active) = self.registry.active.lock() {
            active.remove(&self.thread);
        }
    }
}

#[derive(Debug, Clone)]
pub struct TlsIdentity {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

pub struct SharedHost {
    pub streams: Mutex<StreamTable>,
    pub jobs: Mutex<JobManager>,
    pub wordlists: Mutex<WordlistTable>,
    /// Batch item handlers registered by loaded components.
    pub runners: RunnerRegistry,
    pub proxies: Vec<ProxyConfig>,
    pub tls_identities: Mutex<HashMap<String, TlsIdentity>>,
    proxy_cursor: AtomicUsize,
}

impl SharedHost {
    pub fn from_scope(scope: &Scope) -> Self {
        let mut proxies = Vec::new();
        for raw in &scope.proxies {
            match ProxyConfig::parse(raw) {
                Ok(proxy) => proxies.push(proxy),
                Err(error) => eprintln!("wind-pi: warning: ignoring proxy {raw}: {error}"),
            }
        }
        Self {
            streams: Mutex::new(StreamTable::default()),
            jobs: Mutex::new(JobManager::default()),
            wordlists: Mutex::new(WordlistTable::default()),
            runners: RunnerRegistry::default(),
            proxies,
            tls_identities: Mutex::new(HashMap::new()),
            proxy_cursor: AtomicUsize::new(0),
        }
    }

    /// Attaches a process-wide runner registry while keeping all other state
    /// (streams, jobs, kv) private to this component.
    pub fn with_runners(mut self, runners: RunnerRegistry) -> Self {
        self.runners = runners;
        self
    }

    /// Rotates over the configured proxies. `None` means a direct connection.
    pub fn proxy(&self) -> Option<&ProxyConfig> {
        if self.proxies.is_empty() {
            return None;
        }
        let index = self.proxy_cursor.fetch_add(1, Ordering::Relaxed) % self.proxies.len();
        self.proxies.get(index)
    }
}

impl Default for SharedHost {
    fn default() -> Self {
        Self {
            streams: Mutex::new(StreamTable::default()),
            jobs: Mutex::new(JobManager::default()),
            wordlists: Mutex::new(WordlistTable::default()),
            runners: RunnerRegistry::default(),
            proxies: Vec::new(),
            tls_identities: Mutex::new(HashMap::new()),
            proxy_cursor: AtomicUsize::new(0),
        }
    }
}
