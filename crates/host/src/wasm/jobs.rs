//! Host-side long-running batch jobs.
//!
//! A component call returns a job id immediately; the host runs the batch on
//! worker threads and the component polls for progress. Protocol state machines
//! stay in the component; this module only executes declarative HTTP/TCP work.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::wasm::Scope;
use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::http;
use crate::wasm::net;
use crate::wasm::proxy::ProxyConfig;
use crate::wasm::shared::ItemRunner;
use crate::wasm::state::HostState;

const MAX_FINDINGS: usize = 500;
const JOB_TTL: Duration = Duration::from_secs(600);
const CIRCUIT_DEFAULT_THRESHOLD: usize = 5;
const CIRCUIT_DEFAULT_COOLDOWN_MS: u64 = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobStatus {
    Running,
    Done,
    Cancelled,
    #[allow(dead_code)]
    Error,
}

impl JobStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Error => "error",
        }
    }
}

struct JobState {
    id: String,
    kind: String,
    status: JobStatus,
    total: usize,
    done: usize,
    done_indexes: Vec<usize>,
    dropped: usize,
    findings: Vec<Value>,
    hits: Vec<Value>,
    error: Option<String>,
    started_ms: u64,
    finished_ms: u64,
}

/// Generic cooperative-stop control shared by a job's workers.
///
/// The host never interprets a payload: a runner marks a job as won through
/// `record_hit`, and other runners observe it through `should_stop`. This is
/// the host-side equivalent ofHydra's stop-on-first hit, kept protocol-neutral.
pub struct JobStop {
    cancel: AtomicBool,
    stop_after: usize,
    hits: AtomicUsize,
}

impl JobStop {
    fn new(stop_after: usize) -> Self {
        Self {
            cancel: AtomicBool::new(false),
            stop_after,
            hits: AtomicUsize::new(0),
        }
    }

    pub fn should_stop(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn trigger(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Records a hit. Returns true when this hit is the one that flips the
    /// job into the stopping state (so the caller can trigger cancellation).
    fn record_hit(&self) -> bool {
        let count = self.hits.fetch_add(1, Ordering::Relaxed) + 1;
        if self.stop_after > 0 && count >= self.stop_after {
            self.trigger();
            return true;
        }
        false
    }
}

pub struct Job {
    state: Mutex<JobState>,
    cancel: AtomicBool,
    stop: JobStop,
}

impl Job {
    fn new(id: String, kind: String, total: usize, stop_after: usize) -> Self {
        Self {
            state: Mutex::new(JobState {
                id,
                kind,
                status: JobStatus::Running,
                total,
                done: 0,
                done_indexes: Vec::new(),
                dropped: 0,
                findings: Vec::new(),
                hits: Vec::new(),
                error: None,
                started_ms: now_ms(),
                finished_ms: 0,
            }),
            cancel: AtomicBool::new(false),
            stop: JobStop::new(stop_after),
        }
    }

    pub fn id(&self) -> String {
        self.state
            .lock()
            .map(|state| state.id.clone())
            .unwrap_or_default()
    }

    /// Records a successful hit reported by a runner, then flips the shared
    /// stop flag when the configured threshold is reached.
    pub fn record_hit(&self, hit: Value) -> bool {
        let mut triggered = false;
        if let Ok(mut state) = self.state.lock() {
            if state.hits.len() < MAX_FINDINGS {
                state.hits.push(hit);
            } else {
                state.dropped += 1;
            }
            triggered = self.stop.record_hit();
        }
        if triggered {
            self.cancel.store(true, Ordering::Relaxed);
        }
        triggered
    }

    pub fn should_stop(&self) -> bool {
        self.stop.should_stop()
    }

    fn add(&self, finding: Value) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.done += 1;
        if let Some(index) = finding.get("index").and_then(Value::as_u64) {
            state.done_indexes.push(index as usize);
        }
        if state.findings.len() < MAX_FINDINGS {
            state.findings.push(finding);
        } else {
            state.dropped += 1;
        }
    }

    fn finish(&self, status: JobStatus, error: Option<String>) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.status = status;
        state.error = error;
        state.finished_ms = now_ms();
    }

    fn checkpoint(&self, spec: &Value, status: &str) -> Value {
        let Ok(state) = self.state.lock() else {
            return json!({"status": "error", "error": "job lock poisoned"});
        };
        json!({
            "job_id": state.id,
            "kind": state.kind,
            "status": status,
            "spec": spec,
            "done": state.done,
            "done_indexes": state.done_indexes,
            "hits": state.hits,
            "total": state.total,
            "updated_ms": now_ms(),
        })
    }

    fn snapshot(&self) -> Value {
        let Ok(state) = self.state.lock() else {
            return json!({ "status": "error", "error": "job lock poisoned" });
        };
        // Items finish in whatever order the workers get to them, but a caller
        // reads `findings[0]` as "the first submitted item". Sorting by index
        // makes the array match the item list instead of the completion order;
        // findings without an index keep their place at the end.
        let mut findings = state.findings.clone();
        findings.sort_by_key(|finding| {
            finding
                .get("index")
                .and_then(Value::as_u64)
                .unwrap_or(u64::MAX)
        });
        json!({
            "job_id": state.id,
            "kind": state.kind,
            "status": state.status.as_str(),
            "total": state.total,
            "done": state.done,
            "dropped": state.dropped,
            "findings": findings,
            "hits": state.hits,
            "error": state.error,
            "started_ms": state.started_ms,
            "finished_ms": state.finished_ms,
        })
    }
}

#[derive(Default)]
pub struct JobManager {
    next_id: u64,
    jobs: HashMap<String, Arc<Job>>,
}

impl JobManager {
    fn sweep(&mut self) {
        let now = now_ms();
        self.jobs.retain(|_, job| {
            let Ok(state) = job.state.lock() else {
                return false;
            };
            state.status == JobStatus::Running
                || now.saturating_sub(state.finished_ms) < JOB_TTL.as_millis() as u64
        });
    }

    fn get(&self, id: &str) -> Option<Arc<Job>> {
        self.jobs.get(id).cloned()
    }
}

impl HostState {
    pub fn op_job_start(&mut self, value: &Value) -> Result<String, HostError> {
        // A `runner` names a component tool that handles one item at a time.
        // Without it the batch uses one of the two built-in kinds below.
        let runner_name = value
            .get("runner")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        let runner: Option<Arc<dyn ItemRunner>> = match &runner_name {
            Some(name) => {
                if self.shared.runners.in_runner_context() {
                    return Err(HostError::Denied(
                        "a job runner cannot start another plugin job from inside a worker".into(),
                    ));
                }
                let entry = self
                    .shared
                    .runners
                    .resolve(name)
                    .map_err(HostError::Invalid)?;
                // Calling into the same single-instance component would wait for
                // the instance its own caller is holding.
                if entry.runner.component_id() == self.component_id && entry.pool_max < 2 {
                    return Err(HostError::Invalid(format!(
                        "runner {} lives in this single-instance component and would deadlock its own worker; \
                         raise the component instance limit or move the runner to a stateless component",
                        entry.runner.tool_id()
                    )));
                }
                Some(entry.runner.clone())
            }
            None => None,
        };
        let kind = if runner.is_some() {
            "plugin".to_string()
        } else {
            required_str(value, "kind")?
        };
        let (items, concurrency, rate_per_sec) = match kind.as_str() {
            "plugin" => {
                let items = value
                    .get("items")
                    .and_then(Value::as_array)
                    .ok_or_else(|| HostError::Invalid("missing items".into()))?
                    .clone();
                let concurrency = clamp_usize(value.get("concurrency"), 1, 64, 4);
                let rate = clamp_usize(value.get("rate_per_sec"), 0, 1000, 0);
                (items, concurrency, rate)
            }
            "http_batch" => {
                let items = value
                    .get("requests")
                    .and_then(Value::as_array)
                    .ok_or_else(|| HostError::Invalid("missing requests".into()))?
                    .clone();
                let concurrency = clamp_usize(value.get("concurrency"), 1, 64, 4);
                let rate = clamp_usize(value.get("rate_per_sec"), 0, 1000, 0);
                (items, concurrency, rate)
            }
            "tcp_batch" => {
                let items = value
                    .get("targets")
                    .and_then(Value::as_array)
                    .ok_or_else(|| HostError::Invalid("missing targets".into()))?
                    .clone();
                let concurrency = clamp_usize(value.get("concurrency"), 1, 64, 8);
                let rate = clamp_usize(value.get("rate_per_sec"), 0, 1000, 0);
                (items, concurrency, rate)
            }
            other => {
                return Err(HostError::Invalid(format!(
                    "unsupported job kind {other}; use http_batch, tcp_batch, or runner"
                )));
            }
        };
        if items.is_empty() {
            return Err(HostError::Invalid("job has no work items".into()));
        }
        let adaptive = value
            .get("adaptive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let stop_after = clamp_usize(value.get("stop_after"), 0, 10_000, 0);
        let retries = clamp_usize(value.get("retries"), 0, 5, 0);
        let retry_delay_ms = value
            .get("retry_delay_ms")
            .and_then(Value::as_u64)
            .unwrap_or(250)
            .clamp(0, 10_000);
        let circuit_break = value
            .get("circuit_break")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let circuit_threshold = clamp_usize(
            value.get("circuit_threshold"),
            1,
            50,
            CIRCUIT_DEFAULT_THRESHOLD,
        );
        let circuit_cooldown_ms = value
            .get("circuit_cooldown_ms")
            .and_then(Value::as_u64)
            .unwrap_or(CIRCUIT_DEFAULT_COOLDOWN_MS)
            .clamp(100, 60_000);
        let total = items.len();
        let scope = self.scope.clone();
        let proxy = self.shared.proxy().cloned();
        let mut manager = self
            .shared
            .jobs
            .lock()
            .map_err(|_| HostError::Runtime("job manager poisoned".into()))?;
        manager.sweep();
        manager.next_id = manager.next_id.wrapping_add(1);
        let id = value
            .get("resume_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("j{}", manager.next_id));
        let job = Arc::new(Job::new(id.clone(), kind.clone(), total, stop_after));
        manager.jobs.insert(id.clone(), job.clone());
        drop(manager);
        let checkpoint_path = self.data_dir.join("jobs").join(format!("{id}.json"));
        let spec = value.clone();
        write_checkpoint(&checkpoint_path, &job.checkpoint(&spec, "running"))?;

        let kind_for_thread = kind.clone();
        std::thread::spawn(move || {
            run_job(
                job,
                kind_for_thread,
                runner,
                items,
                concurrency,
                rate_per_sec,
                retries,
                retry_delay_ms,
                adaptive,
                circuit_break,
                circuit_threshold,
                circuit_cooldown_ms,
                checkpoint_path,
                spec,
                scope,
                proxy,
            );
        });
        Ok(json!({
            "job_id": id,
            "kind": kind,
            "total": total,
        })
        .to_string())
    }

    pub fn op_job_resume(&mut self, value: &Value) -> Result<String, HostError> {
        let id = required_str(value, "job_id")?;
        let path = self.data_dir.join("jobs").join(format!("{id}.json"));
        let text = std::fs::read_to_string(&path)
            .map_err(|error| HostError::Runtime(format!("checkpoint read: {error}")))?;
        let checkpoint: Value = serde_json::from_str(&text)
            .map_err(|error| HostError::Runtime(format!("checkpoint parse: {error}")))?;
        let status = checkpoint
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("");
        if status == "done" || status == "cancelled" {
            return Ok(checkpoint.to_string());
        }
        let done: HashSet<usize> = checkpoint
            .get("done_indexes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_u64)
                    .map(|index| index as usize)
                    .collect()
            })
            .unwrap_or_default();
        let mut spec = checkpoint
            .get("spec")
            .cloned()
            .ok_or_else(|| HostError::Invalid("checkpoint missing spec".into()))?;
        let key = match spec.get("kind").and_then(Value::as_str) {
            Some("http_batch") => "requests",
            Some("tcp_batch") => "targets",
            Some("plugin") => "items",
            other => return Err(HostError::Invalid(format!("bad checkpoint kind {other:?}"))),
        };
        let remaining = spec
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| !done.contains(index))
                    .map(|(_, item)| item.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if remaining.is_empty() {
            return Ok(checkpoint.to_string());
        }
        spec[key] = json!(remaining);
        spec["resume_id"] = json!(id);
        self.op_job_start(&spec)
    }

    pub fn op_job_poll(&mut self, value: &Value) -> Result<String, HostError> {
        let id = required_str(value, "job_id")?;
        let wait_ms = value
            .get("wait_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(25_000);
        let job = {
            let manager = self
                .shared
                .jobs
                .lock()
                .map_err(|_| HostError::Runtime("job manager poisoned".into()))?;
            manager
                .get(&id)
                .ok_or_else(|| HostError::Invalid(format!("job not found: {id}")))?
        };
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        loop {
            let snapshot = job.snapshot();
            let status = snapshot
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("error");
            if status != "running" || Instant::now() >= deadline {
                return Ok(snapshot.to_string());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    pub fn op_job_cancel(&mut self, value: &Value) -> Result<String, HostError> {
        let id = required_str(value, "job_id")?;
        let job = {
            let manager = self
                .shared
                .jobs
                .lock()
                .map_err(|_| HostError::Runtime("job manager poisoned".into()))?;
            manager
                .get(&id)
                .ok_or_else(|| HostError::Invalid(format!("job not found: {id}")))?
        };
        job.cancel.store(true, Ordering::Relaxed);
        Ok(json!({ "job_id": id, "status": "cancelling" }).to_string())
    }

    /// Cooperative stop check used from inside a runner.
    ///
    /// Returns `{stop: bool}` so the payload shape stays stable as more
    /// scheduling signals are added. Unknown jobs are never told to stop.
    pub fn op_job_should_stop(&mut self, value: &Value) -> Result<String, HostError> {
        let id = required_str(value, "job_id")?;
        let job = {
            let manager = self
                .shared
                .jobs
                .lock()
                .map_err(|_| HostError::Runtime("job manager poisoned".into()))?;
            manager.get(&id)
        };
        let stop = job.map(|job| job.should_stop()).unwrap_or(false);
        Ok(json!({ "stop": stop }).to_string())
    }

    /// Reports a successful hit from inside a runner and arms stop-on-hit.
    pub fn op_job_report_hit(&mut self, value: &Value) -> Result<String, HostError> {
        let id = required_str(value, "job_id")?;
        let job = {
            let manager = self
                .shared
                .jobs
                .lock()
                .map_err(|_| HostError::Runtime("job manager poisoned".into()))?;
            manager
                .get(&id)
                .ok_or_else(|| HostError::Invalid(format!("job not found: {id}")))?
        };
        let mut hit = value.clone();
        if let Value::Object(map) = &mut hit {
            map.remove("job_id");
        }
        let triggered = job.record_hit(hit);
        Ok(json!({ "job_id": id, "stop_triggered": triggered }).to_string())
    }
}

#[allow(clippy::too_many_arguments)]
fn run_job(
    job: Arc<Job>,
    kind: String,
    runner: Option<Arc<dyn ItemRunner>>,
    items: Vec<Value>,
    concurrency: usize,
    rate_per_sec: usize,
    retries: usize,
    retry_delay_ms: u64,
    adaptive: bool,
    circuit_break: bool,
    circuit_threshold: usize,
    circuit_cooldown_ms: u64,
    checkpoint_path: PathBuf,
    spec: Value,
    scope: Scope,
    proxy: Option<ProxyConfig>,
) {
    let queue = Arc::new(Mutex::new(
        items.into_iter().enumerate().collect::<VecDeque<_>>(),
    ));
    let gate = Arc::new(RateGate::new(rate_per_sec));
    let consecutive_failures = Arc::new(AtomicUsize::new(0));
    let cooldown_until = Arc::new(Mutex::new(None::<Instant>));
    let mut workers = Vec::new();
    for _ in 0..concurrency.max(1) {
        let job = job.clone();
        let queue = queue.clone();
        let gate = gate.clone();
        let scope = scope.clone();
        let proxy = proxy.clone();
        let kind = kind.clone();
        let runner = runner.clone();
        let consecutive_failures = consecutive_failures.clone();
        let cooldown_until = cooldown_until.clone();
        let checkpoint_path = checkpoint_path.clone();
        let spec = spec.clone();
        workers.push(std::thread::spawn(move || {
            loop {
                if job.cancel.load(Ordering::Relaxed) || job.should_stop() {
                    break;
                }
                let Some((index, mut item)) =
                    queue.lock().ok().and_then(|mut queue| queue.pop_front())
                else {
                    break;
                };
                // Runner tools need the job id to report hits / poll stop.
                // Inject it generically; the host never interprets its meaning.
                if let Value::Object(map) = &mut item {
                    map.entry("job_id".to_string())
                        .or_insert_with(|| Value::String(job.id()));
                }
                if circuit_break {
                    loop {
                        let until = cooldown_until.lock().ok().and_then(|value| *value);
                        match until {
                            Some(deadline) if deadline > Instant::now() => {
                                std::thread::sleep(Duration::from_millis(50));
                            }
                            _ => {
                                if let Ok(mut value) = cooldown_until.lock() {
                                    *value = None;
                                }
                                break;
                            }
                        }
                    }
                }
                gate.wait();
                let mut attempt = 0usize;
                let result = loop {
                    let result = match runner.as_ref() {
                        Some(runner) => runner.run(&item),
                        None => match kind.as_str() {
                            "http_batch" => http::run_request(&scope, proxy.as_ref(), &item, None),
                            "tcp_batch" => net::probe_once(&scope, proxy.as_ref(), &item),
                            _ => Err(format!("unsupported job kind {kind}")),
                        },
                    };
                    if result.is_ok() || attempt >= retries {
                        break result;
                    }
                    attempt += 1;
                    if retry_delay_ms > 0 {
                        std::thread::sleep(Duration::from_millis(retry_delay_ms));
                    }
                };
                if circuit_break {
                    let server_error = match &result {
                        Ok(value) => matches!(
                            value.get("status").and_then(Value::as_u64),
                            Some(status) if status >= 500
                        ),
                        Err(_) => true,
                    };
                    if server_error {
                        let failures = consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
                        if failures >= circuit_threshold {
                            if let Ok(mut until) = cooldown_until.lock() {
                                *until = Some(
                                    Instant::now() + Duration::from_millis(circuit_cooldown_ms),
                                );
                            }
                            consecutive_failures.store(0, Ordering::Relaxed);
                        }
                    } else {
                        consecutive_failures.store(0, Ordering::Relaxed);
                    }
                }
                if adaptive {
                    match &result {
                        Ok(value) => {
                            let status = value.get("status").and_then(Value::as_u64).unwrap_or(0);
                            if status == 429 || status == 503 {
                                gate.penalize();
                            } else {
                                gate.reward();
                            }
                        }
                        Err(_) => gate.penalize(),
                    }
                }
                let finding = match result {
                    Ok(value) => json!({ "index": index, "ok": true, "result": value }),
                    Err(error) => json!({ "index": index, "ok": false, "error": error }),
                };
                job.add(finding);
                let status = if job.cancel.load(Ordering::Relaxed) {
                    "cancelled"
                } else {
                    "running"
                };
                let _ = write_checkpoint(&checkpoint_path, &job.checkpoint(&spec, status));
            }
        }));
    }
    for worker in workers {
        let _ = worker.join();
    }
    let final_status = if job.cancel.load(Ordering::Relaxed) {
        JobStatus::Cancelled
    } else {
        JobStatus::Done
    };
    job.finish(final_status, None);
    let _ = write_checkpoint(
        &checkpoint_path,
        &job.checkpoint(&spec, final_status.as_str()),
    );
}

fn write_checkpoint(path: &PathBuf, value: &Value) -> Result<(), HostError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| HostError::Runtime(format!("checkpoint dir: {error}")))?;
    }
    std::fs::write(path, value.to_string())
        .map_err(|error| HostError::Runtime(format!("checkpoint write: {error}")))
}

struct RateGate {
    base_ms: u64,
    interval_ms: AtomicU64,
    next: Mutex<Instant>,
}

impl RateGate {
    fn new(rate_per_sec: usize) -> Self {
        let base_ms = if rate_per_sec == 0 {
            0
        } else {
            (1000 / rate_per_sec.max(1)) as u64
        };
        Self {
            base_ms,
            interval_ms: AtomicU64::new(base_ms),
            next: Mutex::new(Instant::now()),
        }
    }

    fn penalize(&self) {
        if self.base_ms == 0 {
            return;
        }
        let current = self.interval_ms.load(Ordering::Relaxed);
        self.interval_ms
            .store((current * 2).min(5_000), Ordering::Relaxed);
    }

    fn reward(&self) {
        if self.base_ms == 0 {
            return;
        }
        let current = self.interval_ms.load(Ordering::Relaxed);
        let next = (current * 9 / 10).max(self.base_ms);
        self.interval_ms.store(next, Ordering::Relaxed);
    }

    fn wait(&self) {
        let interval_ms = self.interval_ms.load(Ordering::Relaxed);
        if interval_ms == 0 {
            return;
        }
        let interval = Duration::from_millis(interval_ms);
        let at = {
            let Ok(mut next) = self.next.lock() else {
                return;
            };
            let now = Instant::now();
            if *next < now {
                *next = now;
            }
            let at = *next;
            *next += interval;
            at
        };
        let now = Instant::now();
        if at > now {
            std::thread::sleep(at - now);
        }
    }
}

fn clamp_usize(value: Option<&Value>, min: usize, max: usize, default: usize) -> usize {
    value
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(default)
        .clamp(min, max)
}

fn required_str(value: &Value, key: &str) -> Result<String, HostError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| HostError::Invalid(format!("missing {key}")))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::shared::SharedHost;
    use crate::wasm::state::HostState;
    use std::collections::{HashMap, HashSet};

    fn state() -> HostState {
        HostState::new(
            "test".into(),
            crate::test_support::temp_dir("job"),
            Scope::default(),
            HashSet::from(["job".to_string()]),
            HashMap::new(),
            Arc::new(SharedHost::default()),
        )
    }

    #[test]
    fn writes_checkpoint_and_resume_reports_done() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        });
        let data = crate::test_support::temp_dir("job-checkpoint");
        let mut state = HostState::new(
            "test".into(),
            data.clone(),
            Scope::default(),
            HashSet::from(["job".to_string()]),
            HashMap::new(),
            Arc::new(SharedHost::default()),
        );
        let started = state
            .op_job_start(&json!({
                "kind": "http_batch",
                "requests": [{ "url": format!("http://127.0.0.1:{port}/x") }]
            }))
            .unwrap();
        let started: Value = serde_json::from_str(&started).unwrap();
        let id = started["job_id"].as_str().unwrap();
        let _ = state
            .op_job_poll(&json!({ "job_id": id, "wait_ms": 3000 }))
            .unwrap();
        let path = data.join("jobs").join(format!("{id}.json"));
        let checkpoint: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(checkpoint["status"], "done");
        assert_eq!(checkpoint["done_indexes"][0], 0);
        let resumed = state.op_job_resume(&json!({ "job_id": id })).unwrap();
        let resumed: Value = serde_json::from_str(&resumed).unwrap();
        assert_eq!(resumed["status"], "done");
    }

    #[test]
    fn rate_gate_penalizes_and_recovers() {
        let gate = RateGate::new(10);
        let base = gate.interval_ms.load(Ordering::Relaxed);
        gate.penalize();
        assert!(gate.interval_ms.load(Ordering::Relaxed) > base);
        gate.reward();
        assert!(gate.interval_ms.load(Ordering::Relaxed) >= base);
    }

    #[test]
    fn runs_http_batch_and_reports_progress() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 1024];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });
        let mut state = state();
        let started = state
            .op_job_start(&json!({
                "kind": "http_batch",
                "requests": [
                    { "url": format!("http://127.0.0.1:{port}/a") },
                    { "url": format!("http://127.0.0.1:{port}/b") }
                ],
                "concurrency": 2
            }))
            .unwrap();
        let job_id = serde_json::from_str::<Value>(&started).unwrap()["job_id"]
            .as_str()
            .unwrap()
            .to_string();
        let polled = state
            .op_job_poll(&json!({ "job_id": job_id, "wait_ms": 3000 }))
            .unwrap();
        let polled: Value = serde_json::from_str(&polled).unwrap();
        assert_eq!(polled["status"], "done");
        assert_eq!(polled["done"], 2);
    }

    struct StubRunner {
        component: &'static str,
        tool: &'static str,
        calls: Arc<AtomicUsize>,
    }

    impl ItemRunner for StubRunner {
        fn component_id(&self) -> &str {
            self.component
        }

        fn tool_id(&self) -> &str {
            self.tool
        }

        fn run(&self, item: &Value) -> Result<Value, String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(json!({ "echo": item }))
        }
    }

    fn register_runner(
        state: &HostState,
        name: &str,
        component: &'static str,
        tool: &'static str,
        pool_max: usize,
    ) -> Arc<AtomicUsize> {
        let calls = Arc::new(AtomicUsize::new(0));
        state.shared.runners.register(
            name.to_string(),
            Arc::new(crate::wasm::shared::RunnerEntry {
                runner: Arc::new(StubRunner {
                    component,
                    tool,
                    calls: calls.clone(),
                }),
                pool_max,
            }),
        );
        calls
    }

    #[test]
    fn plugin_runner_executes_every_item_and_keeps_order() {
        let mut state = state();
        let calls = register_runner(&state, "worker::echo", "worker", "echo", 4);
        let started = state
            .op_job_start(&json!({
                "runner": "worker::echo",
                "items": [{ "n": 0 }, { "n": 1 }, { "n": 2 }],
                "concurrency": 2
            }))
            .unwrap();
        assert!(serde_json::from_str::<Value>(&started).unwrap()["total"] == 3);
        let polled = state
            .op_job_poll(&json!({ "job_id": "j1", "wait_ms": 3000 }))
            .unwrap();
        let polled: Value = serde_json::from_str(&polled).unwrap();
        assert_eq!(polled["status"], "done");
        assert_eq!(polled["done"], 3);
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        let findings = polled["findings"].as_array().unwrap();
        assert_eq!(findings.len(), 3);
        // The host injects `job_id` into every item; echo reflects it back.
        // Findings are ordered by `index`, not by completion order, so a caller
        // can read `findings[n]` as item n even with concurrency > 1.
        let order: Vec<u64> = findings
            .iter()
            .map(|finding| finding["result"]["echo"]["n"].as_u64().unwrap())
            .collect();
        assert_eq!(order, vec![0, 1, 2]);
        assert_eq!(findings[0]["result"]["echo"]["job_id"], json!("j1"));
    }

    #[test]
    fn stop_after_hit_records_hit_and_arms_the_stop_flag() {
        let mut state = state();
        register_runner(&state, "worker::echo", "worker", "echo", 4);
        state
            .op_job_start(&json!({
                "runner": "worker::echo",
                "items": [{ "n": 0 }, { "n": 1 }],
                "concurrency": 1,
                "stop_after": 1
            }))
            .unwrap();

        let job = state.shared.jobs.lock().unwrap().get("j1").unwrap();
        assert!(!job.should_stop());
        assert!(job.record_hit(json!({ "user": "u", "ok": true })));
        assert!(job.should_stop());
        let snap = job.snapshot();
        assert_eq!(snap["hits"].as_array().unwrap().len(), 1);
        assert_eq!(snap["hits"][0]["user"], json!("u"));

        // A second hit is still recorded even after stop was triggered.
        job.record_hit(json!({ "user": "v", "ok": true }));
        assert_eq!(job.snapshot()["hits"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn should_stop_method_observes_the_job_flag() {
        let mut state = state();
        register_runner(&state, "worker::echo", "worker", "echo", 4);
        state
            .op_job_start(&json!({
                "runner": "worker::echo",
                "items": [{ "n": 0 }, { "n": 1 }, { "n": 2 }, { "n": 3 }],
                "concurrency": 1,
                "stop_after": 1
            }))
            .unwrap();
        let job = state.shared.jobs.lock().unwrap().get("j1").unwrap();
        let before: Value = serde_json::from_str(
            &state
                .op_job_should_stop(&json!({ "job_id": "j1" }))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(before["stop"], false);
        state
            .op_job_report_hit(&json!({ "job_id": "j1", "user": "admin" }))
            .unwrap();
        let after: Value = serde_json::from_str(
            &state
                .op_job_should_stop(&json!({ "job_id": "j1" }))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(after["stop"], true);
        assert_eq!(job.snapshot()["hits"][0]["user"], json!("admin"));
        assert!(job.snapshot()["hits"][0].get("job_id").is_none());
    }

    #[test]
    fn runner_from_a_single_instance_component_is_rejected() {
        let mut state = state();
        register_runner(&state, "test::echo", "test", "echo", 1);
        let started = state.op_job_start(&json!({
            "runner": "test::echo",
            "items": [{ "n": 0 }]
        }));
        let Err(HostError::Invalid(message)) = started else {
            panic!("expected the job to be rejected");
        };
        assert!(message.contains("deadlock"), "{message}");
    }

    #[test]
    fn a_runner_cannot_start_another_plugin_job() {
        let mut state = state();
        register_runner(&state, "worker::echo", "worker", "echo", 4);
        let shared = state.shared.clone();
        let started = shared.runners.run_guarded(|| {
            state.op_job_start(&json!({
                "runner": "worker::echo",
                "items": [{ "n": 0 }]
            }))
        });
        assert!(matches!(started, Err(HostError::Denied(_))));
    }

    #[test]
    fn resume_only_runs_the_remaining_plugin_items() {
        let mut state = state();
        let calls = register_runner(&state, "worker::echo", "worker", "echo", 4);
        let jobs_dir = state.data_dir.join("jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        let spec = json!({
            "kind": "plugin",
            "runner": "worker::echo",
            "items": [{ "n": 0 }, { "n": 1 }, { "n": 2 }]
        });
        std::fs::write(
            jobs_dir.join("p1.json"),
            json!({
                "job_id": "p1",
                "kind": "plugin",
                "status": "running",
                "spec": spec,
                "done": 1,
                "done_indexes": [0],
                "total": 3,
                "updated_ms": 0
            })
            .to_string(),
        )
        .unwrap();
        let resumed = state.op_job_resume(&json!({ "job_id": "p1" })).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&resumed).unwrap()["total"], 2);
        let polled = state
            .op_job_poll(&json!({ "job_id": "p1", "wait_ms": 3000 }))
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&polled).unwrap()["done"], 2);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn unknown_runner_lists_what_is_registered() {
        let state = state();
        register_runner(&state, "worker::echo", "worker", "echo", 4);
        let error = match state.shared.runners.resolve("nope") {
            Ok(_) => panic!("an unknown runner should not resolve"),
            Err(error) => error,
        };
        assert!(error.contains("worker::echo"), "{error}");
        assert!(state.shared.runners.resolve("echo").is_ok());
        assert!(state.shared.runners.resolve("worker").is_ok());
    }
}
