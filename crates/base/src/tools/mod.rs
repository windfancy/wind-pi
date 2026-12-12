//! Tool declarations, execution context, and the registry the agent loop uses.

pub mod bash;
pub mod edit;
pub mod find;
pub mod gate;
pub mod glob;
pub mod grep;
pub mod ls;
pub mod port;
#[cfg(windows)]
pub mod powershell;
pub mod question;
pub mod read;
pub mod truncate;
pub mod walk;
pub mod write;

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::types::{Image, ToolSpec};
use wind_pi_kern::ports::tool::ToolPort as _;

/// What the front end decided about one approval request.
///
/// `AllowTool` and `AllowCeiling` are remembered for the rest of the session
/// by [`Grants`], so a long turn that calls one tool repeatedly asks once. The
/// front end records them; the tool only reads what it was granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// Run this call once; ask again next time.
    AllowOnce,
    /// Run this tool for the rest of the session without asking.
    AllowTool,
    /// Raise the session's risk ceiling to this call's level.
    AllowCeiling,
    Deny,
}

impl ApprovalDecision {
    pub fn is_allowed(self) -> bool {
        !matches!(self, Self::Deny)
    }
}

/// Session-scoped authorizations collected through the approval panel.
///
/// The risk ceiling is kept as the front end's own string ("high"): ranking
/// levels is the risk system's job, not this module's, so the type stays free
/// of a `wasm` dependency. An empty value means "no grant".
#[derive(Clone, Debug, Default)]
pub struct Grants {
    inner: std::sync::Arc<Mutex<GrantSet>>,
}

#[derive(Debug, Default)]
struct GrantSet {
    tools: std::collections::HashSet<String>,
    ceiling: Option<String>,
}

impl Grants {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the user allowed this exact tool for the session.
    pub fn allows_tool(&self, tool: &str) -> bool {
        self.lock().tools.contains(tool)
    }

    /// The risk level the session was raised to, if any.
    pub fn ceiling(&self) -> Option<String> {
        self.lock().ceiling.clone()
    }

    pub fn allow_tool(&self, tool: &str) {
        self.lock().tools.insert(tool.to_string());
    }

    /// Records the level the user raised the session to.
    pub fn raise_ceiling(&self, risk: &str) {
        self.lock().ceiling = Some(risk.to_string());
    }

    /// Forgets every grant; a new session starts from `--allow-risk` again.
    pub fn clear(&self) {
        let mut grants = self.lock();
        grants.tools.clear();
        grants.ceiling = None;
    }

    /// Grants as one line, for `/tools` and the status bar.
    pub fn summary(&self) -> Option<String> {
        let grants = self.lock();
        if grants.tools.is_empty() && grants.ceiling.is_none() {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(ceiling) = &grants.ceiling {
            parts.push(format!("ceiling {ceiling}"));
        }
        if !grants.tools.is_empty() {
            let mut tools: Vec<&str> = grants.tools.iter().map(String::as_str).collect();
            tools.sort_unstable();
            parts.push(format!("tools {}", tools.join(", ")));
        }
        Some(parts.join(" · "))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GrantSet> {
        self.inner.lock().expect("grant lock is not poisoned")
    }
}

/// A tool waiting for human approval. TUI supplies the responder; one-shot
/// runs have no handle and fail closed.
#[derive(Clone, Debug)]
pub struct ApprovalHandle {
    tx: mpsc::UnboundedSender<ApprovalRequest>,
}

pub struct ApprovalRequest {
    pub tool: String,
    pub risk: String,
    pub summary: String,
    pub responder: oneshot::Sender<ApprovalDecision>,
}

impl std::fmt::Debug for ApprovalRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ApprovalRequest")
            .field("tool", &self.tool)
            .field("risk", &self.risk)
            .finish_non_exhaustive()
    }
}

impl ApprovalHandle {
    pub fn new(tx: mpsc::UnboundedSender<ApprovalRequest>) -> Self {
        Self { tx }
    }

    /// Asks the front end; a dropped front end counts as denial.
    ///
    /// `cancel` is the run's cancellation token: aborting the turn answers the
    /// question as a denial instead of leaving the tool waiting on a front end
    /// that never answers (the front end still answers, but only if it is
    /// alive and the user has not moved on).
    pub async fn request(
        &self,
        tool: String,
        risk: String,
        summary: String,
        cancel: &CancellationToken,
    ) -> ApprovalDecision {
        let (responder, response) = oneshot::channel();
        if self
            .tx
            .send(ApprovalRequest {
                tool,
                risk,
                summary,
                responder,
            })
            .is_err()
        {
            return ApprovalDecision::Deny;
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => ApprovalDecision::Deny,
            response = response => response.unwrap_or(ApprovalDecision::Deny),
        }
    }
}

/// A question from the model to the user. Dropping the responder counts as a
/// dismissal, so a run that ends never leaves the tool waiting.
pub struct QuestionRequest {
    pub question: String,
    pub options: Vec<String>,
    pub responder: oneshot::Sender<Option<String>>,
}

impl std::fmt::Debug for QuestionRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("QuestionRequest")
            .field("question", &self.question)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// The front end's side of `ask_question`.
#[derive(Clone, Debug)]
pub struct QuestionHandle {
    tx: mpsc::UnboundedSender<QuestionRequest>,
}

impl QuestionHandle {
    pub fn new(tx: mpsc::UnboundedSender<QuestionRequest>) -> Self {
        Self { tx }
    }

    /// Puts the question to the user; `None` means it was dismissed or no front
    /// end is attached.
    pub async fn ask(&self, question: String, options: Vec<String>) -> Option<String> {
        let (responder, response) = oneshot::channel();
        if self
            .tx
            .send(QuestionRequest {
                question,
                options,
                responder,
            })
            .is_err()
        {
            return None;
        }
        response.await.unwrap_or(None)
    }
}

/// Execution environment shared by all tools.
#[derive(Debug, Clone)]
pub struct ToolContext {
    pub cwd: PathBuf,
    /// One async lock per file so concurrent tools never interleave writes.
    file_locks: Arc<Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>>,
    approval: Option<ApprovalHandle>,
    questions: Option<QuestionHandle>,
    cancel: CancellationToken,
    grants: Grants,
}

impl ToolContext {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            file_locks: Arc::new(Mutex::new(HashMap::new())),
            approval: None,
            questions: None,
            cancel: CancellationToken::new(),
            grants: Grants::new(),
        }
    }

    /// Resolves a tool path against the working directory.
    pub fn resolve(&self, path: &str) -> PathBuf {
        let path = PathBuf::from(path);
        if path.is_absolute() {
            path
        } else {
            self.cwd.join(path)
        }
    }

    /// Lossy display form of a path, for tool result text.
    pub fn display(&self, path: &Path) -> String {
        path.display().to_string()
    }

    pub fn with_approval(mut self, approval: Option<ApprovalHandle>) -> Self {
        self.approval = approval;
        self
    }

    pub fn approval(&self) -> Option<&ApprovalHandle> {
        self.approval.as_ref()
    }

    pub fn with_questions(mut self, questions: Option<QuestionHandle>) -> Self {
        self.questions = questions;
        self
    }

    pub fn questions(&self) -> Option<&QuestionHandle> {
        self.questions.as_ref()
    }

    /// The run's cancellation token, so a tool waiting on the user can stop.
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn cancel(&self) -> &CancellationToken {
        &self.cancel
    }

    /// Session-scoped approvals the user already gave.
    pub fn with_grants(mut self, grants: Grants) -> Self {
        self.grants = grants;
        self
    }

    pub fn grants(&self) -> &Grants {
        &self.grants
    }

    /// Serializes mutations of one file across concurrently running tools.
    pub fn file_lock(&self, path: &Path) -> Arc<AsyncMutex<()>> {
        let mut locks = self
            .file_locks
            .lock()
            .expect("file lock map is not poisoned");
        locks
            .entry(path.to_path_buf())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }
}

/// What a tool returns to the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub text: String,
    pub is_error: bool,
    /// Structured result for the UI (truncation, exit code, replacement count).
    pub details: Option<Value>,
    /// Images attached to the result (for example, a file read as an image).
    pub images: Vec<Image>,
}

impl ToolOutput {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
            details: None,
            images: Vec::new(),
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
            details: None,
            images: Vec::new(),
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn with_images(mut self, images: Vec<Image>) -> Self {
        self.images = images;
        self
    }
}

/// A command-line tool filter: plain patterns replace the default set,
/// `+pattern` adds tools, and `-pattern` removes them. Patterns support `*` and `?`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolSelection {
    pub plain: Vec<String>,
    pub add: Vec<String>,
    pub remove: Vec<String>,
}

impl ToolSelection {
    /// Sorts raw `--tools`/`--exclude-tools` entries by their leading sign.
    pub fn classify(entries: Vec<String>) -> Self {
        let mut selection = Self::default();
        for entry in entries {
            if let Some(pattern) = entry.strip_prefix('+') {
                selection.add.push(pattern.to_string());
            } else if let Some(pattern) = entry.strip_prefix('-') {
                selection.remove.push(pattern.to_string());
            } else {
                selection.plain.push(entry);
            }
        }
        selection
    }

    pub fn is_empty(&self) -> bool {
        self.plain.is_empty() && self.add.is_empty() && self.remove.is_empty()
    }
}

/// Tool names matching a `*`/`?` pattern.
fn matching_tools(pattern: &str, names: &[String]) -> Vec<String> {
    let regex = tool_pattern_regex(pattern);
    names
        .iter()
        .filter(|name| regex.is_match(name))
        .cloned()
        .collect()
}

/// Compiles `*`/`?` into an anchored regex; every other character is literal.
fn tool_pattern_regex(pattern: &str) -> Regex {
    let mut expression = String::with_capacity(pattern.len() + 4);
    expression.push('^');
    for character in pattern.chars() {
        match character {
            '*' => expression.push_str(".*"),
            '?' => expression.push('.'),
            other => expression.push_str(&regex::escape(&other.to_string())),
        }
    }
    expression.push('$');
    Regex::new(&expression).expect("escaped tool patterns are valid regexes")
}

pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<ToolOutput>> + Send + 'a>>;

/// The level of one call, which a component may raise from the arguments.
pub type ToolRiskFuture<'a> = Pin<Box<dyn Future<Output = crate::risk::RiskLevel> + Send + 'a>>;

/// One callable tool.
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;

    fn spec(&self) -> ToolSpec;

    /// Whether this call may run in the same batch as another tool.
    ///
    /// Built-in tools default to yes: they touch one file at a time through
    /// `ToolContext::file_lock`, so overlapping is safe. A wasm component
    /// declares it per tool, because a plugin with shared state (a session, a
    /// job directory) must not see two calls interleaved.
    fn concurrency_safe(&self) -> bool {
        true
    }

    /// Extra system-prompt text this tool's component wants injected.
    ///
    /// Returned per tool, not per component, so the registry can collect it
    /// from the tool list it already holds; tools of one component return the
    /// same text and the registry keeps one copy.
    fn prompt_section(&self) -> Option<String> {
        None
    }

    /// The static authorization level of this tool.
    ///
    /// `Medium` matches the default `--allow-risk`, so a tool that does not
    /// declare a level keeps behaving exactly as before. Read-only tools
    /// declare `Low` so `--allow-risk low` still lets them run.
    fn risk(&self) -> crate::risk::RiskLevel {
        crate::risk::RiskLevel::Medium
    }

    /// The level for this call, which a component may raise from the arguments.
    ///
    /// Runs before the gate, so the component gets to say "this sqlmap call
    /// shells out" without the host understanding the arguments.
    fn call_risk<'a>(&'a self, arguments: &'a Value) -> ToolRiskFuture<'a> {
        Box::pin(async move {
            let _ = arguments;
            self.risk()
        })
    }

    /// One line describing the tool, shown in the approval panel.
    fn summary(&self) -> String {
        let description = self.spec().description;
        description
            .lines()
            .next()
            .unwrap_or(&description)
            .to_string()
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a>;
}
/// The tools available to one agent run.
///
/// The tool list is shared behind a lock so a running interface can enable or
/// disable tools and reconnect MCP servers without rebuilding the registry:
/// `specs` is read once per turn and cached until something changes, and
/// `execute` looks a tool up by name instead of scanning the list.
pub struct ToolRegistry {
    inner: Arc<Mutex<RegistryInner>>,
    /// The level that runs without a fresh approval (`--allow-risk`).
    risk_limit: crate::risk::RiskLevel,
}

/// The registry's mutable state, behind one lock.
///
/// `order` keeps registration order: the tool declarations are part of the
/// request, so a stable order keeps successive requests comparable (and their
/// prompt caches useful).
#[derive(Default)]
struct RegistryInner {
    tools: HashMap<String, Arc<dyn Tool>>,
    order: Vec<String>,
    hidden: std::collections::BTreeSet<String>,
    /// Bumped by every mutation, so `specs` knows when its cache is stale.
    revision: u64,
    specs: Option<(u64, Vec<ToolSpec>)>,
}

impl RegistryInner {
    fn insert(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.name().to_string();
        if self.tools.insert(name.clone(), tool).is_none() {
            self.order.push(name);
        }
        self.bump();
    }

    fn bump(&mut self) {
        self.revision += 1;
        self.specs = None;
    }

    fn visible_names(&self) -> Vec<String> {
        self.order
            .iter()
            .filter(|name| !self.hidden.contains(*name))
            .cloned()
            .collect()
    }
}

impl ToolRegistry {
    pub fn new(tools: Vec<Box<dyn Tool>>) -> Self {
        let registry = Self {
            inner: Arc::new(Mutex::new(RegistryInner::default())),
            risk_limit: crate::risk::RiskLevel::Medium,
        };
        registry.extend(tools);
        registry
    }

    /// Sets the level that runs without a fresh approval (`--allow-risk`).
    pub fn with_risk_limit(mut self, limit: crate::risk::RiskLevel) -> Self {
        self.risk_limit = limit;
        self
    }

    /// The default coding tool set: read, write, edit, bash, grep, find, ls
    /// (plus powershell on Windows).
    pub fn coding_agent() -> Self {
        let mut tools: Vec<Box<dyn Tool>> = vec![
            Box::new(read::ReadTool),
            Box::new(question::AskQuestionTool),
            Box::new(write::WriteTool),
            Box::new(edit::EditTool),
            Box::new(bash::BashTool::default()),
            Box::new(grep::GrepTool),
            Box::new(find::FindTool),
            Box::new(ls::LsTool),
        ];
        #[cfg(windows)]
        tools.push(Box::new(powershell::PowerShellTool::default()));
        Self::new(tools)
    }

    /// Names of the enabled tools, in registration order.
    pub fn names(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("tool registry lock")
            .visible_names()
    }

    /// Every registered name, including disabled ones.
    pub fn all_names(&self) -> Vec<String> {
        self.inner.lock().expect("tool registry lock").order.clone()
    }

    /// Whether this tool may run beside others; unknown names are allowed to,
    /// because an unknown name fails later anyway.
    pub fn concurrency_safe(&self, name: &str) -> bool {
        let tool = self
            .inner
            .lock()
            .expect("tool registry lock")
            .tools
            .get(name)
            .cloned();
        tool.map(|tool| port::BuiltinTool::metadata(tool.clone()).concurrency_safe(tool.name()))
            .unwrap_or(true)
    }

    /// The static level a tool declares, for `/tools` and the tests.
    pub fn risk_of(&self, name: &str) -> Option<crate::risk::RiskLevel> {
        let tool = self
            .inner
            .lock()
            .expect("tool registry lock")
            .tools
            .get(name)
            .cloned();
        tool.map(|tool| port::to_level(port::BuiltinTool::metadata(tool.clone()).risk(tool.name())))
    }

    /// The component instructions to append to the system prompt, if any.
    ///
    /// Disabled tools are skipped: a tool the user turned off must not keep
    /// injecting advice about itself. The text is deduplicated because every
    /// tool of one component reports the same section.
    pub fn prompt_section(&self) -> Option<String> {
        let inner = self.inner.lock().expect("tool registry lock");
        let mut sections: Vec<String> = Vec::new();
        for name in &inner.order {
            if inner.hidden.contains(name) {
                continue;
            }
            let Some(tool) = inner.tools.get(name) else {
                continue;
            };
            let Some(section) =
                port::BuiltinTool::metadata(tool.clone()).prompt_section(tool.name())
            else {
                continue;
            };
            if !sections.contains(&section) {
                sections.push(section);
            }
        }
        if sections.is_empty() {
            return None;
        }
        sections.sort();
        Some(sections.join("\n\n"))
    }

    /// Appends a tool. Callers are responsible for name uniqueness.
    pub fn push(&self, tool: Box<dyn Tool>) {
        self.inner
            .lock()
            .expect("tool registry lock")
            .insert(Arc::from(tool));
    }

    /// Appends several tools.
    pub fn extend(&self, tools: Vec<Box<dyn Tool>>) {
        let mut inner = self.inner.lock().expect("tool registry lock");
        for tool in tools {
            inner.insert(Arc::from(tool));
        }
    }

    /// Removes one tool by exact name; returns how many were removed.
    pub fn remove(&self, name: &str) -> usize {
        let mut inner = self.inner.lock().expect("tool registry lock");
        if inner.tools.remove(name).is_none() {
            return 0;
        }
        inner.order.retain(|known| known != name);
        inner.hidden.remove(name);
        inner.bump();
        1
    }

    /// Removes every tool whose name starts with `prefix`.
    pub fn remove_prefix(&self, prefix: &str) -> usize {
        let mut inner = self.inner.lock().expect("tool registry lock");
        let doomed: Vec<String> = inner
            .order
            .iter()
            .filter(|name| name.starts_with(prefix))
            .cloned()
            .collect();
        for name in &doomed {
            inner.tools.remove(name);
            inner.hidden.remove(name);
        }
        inner.order.retain(|name| !name.starts_with(prefix));
        inner.bump();
        doomed.len()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.inner
            .lock()
            .expect("tool registry lock")
            .tools
            .contains_key(name)
    }

    /// Hides or shows a registered tool. Returns false for an unknown name.
    pub fn set_enabled(&self, name: &str, enabled: bool) -> bool {
        let mut inner = self.inner.lock().expect("tool registry lock");
        if !inner.tools.contains_key(name) {
            return false;
        }
        if enabled {
            inner.hidden.remove(name);
        } else {
            inner.hidden.insert(name.to_string());
        }
        inner.bump();
        true
    }

    pub fn is_enabled(&self, name: &str) -> bool {
        !self
            .inner
            .lock()
            .expect("tool registry lock")
            .hidden
            .contains(name)
    }

    /// Keeps only tools whose provider name satisfies `keep`.
    pub fn retain(&self, keep: impl Fn(&str) -> bool) {
        let mut inner = self.inner.lock().expect("tool registry lock");
        let doomed: Vec<String> = inner
            .order
            .iter()
            .filter(|name| !keep(name))
            .cloned()
            .collect();
        for name in &doomed {
            inner.tools.remove(name);
            inner.hidden.remove(name);
        }
        inner.order.retain(|name| keep(name));
        inner.bump();
    }

    /// Applies a command-line selection and reports patterns that matched nothing.
    pub fn select(self, selection: &ToolSelection) -> Result<(Self, Vec<String>)> {
        let all = self.names();
        let mut warnings = Vec::new();
        let mut wanted = if selection.plain.is_empty() {
            all.clone()
        } else {
            let mut matched = Vec::new();
            for pattern in &selection.plain {
                let hits = matching_tools(pattern, &all);
                if hits.is_empty() {
                    bail!("unknown tool: {pattern} (available: {})", all.join(", "));
                }
                matched.extend(hits);
            }
            matched
        };
        for pattern in &selection.add {
            let hits = matching_tools(pattern, &all);
            if hits.is_empty() {
                warnings.push(format!("tools +{pattern} matched no tool"));
                continue;
            }
            wanted.extend(hits);
        }
        for pattern in &selection.remove {
            let hits = matching_tools(pattern, &all);
            if hits.is_empty() {
                warnings.push(format!("tools -{pattern} matched no tool"));
                continue;
            }
            wanted.retain(|name| !hits.contains(name));
        }
        wanted.sort();
        wanted.dedup();
        self.retain(|name| wanted.iter().any(|wanted| wanted == name));
        Ok((self, warnings))
    }

    /// Tool declarations sent to the model, rebuilt only after a change.
    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut inner = self.inner.lock().expect("tool registry lock");
        if let Some((revision, specs)) = &inner.specs
            && *revision == inner.revision
        {
            return specs.clone();
        }
        let specs: Vec<ToolSpec> = inner
            .order
            .iter()
            .filter(|name| !inner.hidden.contains(*name))
            .filter_map(|name| inner.tools.get(name))
            .filter_map(|tool| {
                port::BuiltinTool::metadata(tool.clone())
                    .list()
                    .into_iter()
                    .next()
            })
            .map(port::to_ai_spec)
            .collect();
        inner.specs = Some((inner.revision, specs.clone()));
        specs
    }

    /// Runs a tool call. Unknown, disabled, and failing tools become error
    /// results, so the model always receives a tool result for every call.
    pub async fn execute(
        &self,
        name: &str,
        arguments: &Value,
        context: &ToolContext,
    ) -> ToolOutput {
        // The lock is released before the call: a tool may run for minutes.
        let tool = {
            let inner = self.inner.lock().expect("tool registry lock");
            if inner.hidden.contains(name) {
                None
            } else {
                inner.tools.get(name).cloned()
            }
        };
        let Some(tool) = tool else {
            return ToolOutput::error(format!("Unknown tool: {name}"));
        };
        // Every call goes through the `tool` port, so the source (built-in,
        // WASM, MCP) cannot change the call site.
        let call = wind_pi_kern::ports::tool::ToolCall {
            id: String::new(),
            arguments: arguments.to_string(),
            arguments_error: None,
        };
        let metadata = port::BuiltinTool::metadata(tool.clone());
        // Every tool source passes the same gate, so which module produced the
        // tool cannot change what is allowed.
        let risk = port::to_level(metadata.call_risk(&call).await);
        let gate = gate::Gate::new(self.risk_limit, context.grants(), context.approval());
        match gate
            .admit(
                name,
                risk,
                &metadata.summary(name),
                arguments,
                context.cancel(),
            )
            .await
        {
            gate::Admission::Allow => {}
            gate::Admission::Deny(output) => return output,
        }
        match port::BuiltinTool::with_context(tool, context)
            .call(&call)
            .await
        {
            Ok(reply) => port::to_output(reply),
            Err(error) => ToolOutput::error(error),
        }
    }
}

/// Parses tool arguments, naming the tool in the failure message.
pub(crate) fn parse_arguments<T: DeserializeOwned>(value: &Value, tool: &str) -> Result<T> {
    serde_json::from_value(value.clone())
        .map_err(|error| anyhow::anyhow!("invalid arguments for the {tool} tool: {error}"))
}

/// Reads a UTF-8 text file for the editing tools.
pub(crate) async fn read_text_file(path: &Path) -> Result<String> {
    let bytes = tokio::fs::read(path)
        .await
        .with_context(|| format!("Could not read file: {}", path.display()))?;
    String::from_utf8(bytes)
        .with_context(|| format!("File is not valid UTF-8 text: {}", path.display()))
}

/// Writes through a temporary file in the same directory, then renames it over
/// the target, so an interrupted write never leaves a half-written file.
pub(crate) async fn write_atomically(path: PathBuf, content: Vec<u8>) -> Result<()> {
    tokio::task::spawn_blocking(move || write_atomically_blocking(&path, &content))
        .await
        .context("file write task failed")?
}

fn write_atomically_blocking(path: &Path, content: &[u8]) -> Result<()> {
    use std::io::Write;

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("could not create a temporary file in {}", parent.display()))?;
    temp.write_all(content)
        .with_context(|| format!("could not write {}", path.display()))?;
    // Keep the original permissions (notably the executable bit).
    if let Ok(metadata) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(temp.path(), metadata.permissions());
    }
    temp.persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("could not replace {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_and_absolute_paths() {
        let context = ToolContext::new("/work/dir");
        assert_eq!(context.resolve("a.txt"), PathBuf::from("/work/dir/a.txt"));
        assert_eq!(context.resolve("/etc/hosts"), PathBuf::from("/etc/hosts"));
    }

    #[tokio::test]
    async fn unknown_tool_becomes_an_error_result() {
        let registry = ToolRegistry::new(vec![]);
        let output = registry
            .execute("nope", &Value::Null, &ToolContext::new("."))
            .await;
        assert!(output.is_error);
        assert_eq!(output.text, "Unknown tool: nope");
    }

    #[tokio::test]
    async fn an_aborted_run_denies_a_pending_approval() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = ApprovalHandle::new(tx);
        let cancel = CancellationToken::new();
        cancel.cancel();

        let approved = handle
            .request(
                "x".to_string(),
                "high".to_string(),
                "y".to_string(),
                &cancel,
            )
            .await;
        assert_eq!(approved, ApprovalDecision::Deny);
        // The request still reached the front end; it is the run that gave up.
        assert!(rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn an_answer_wins_over_a_later_abort() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = ApprovalHandle::new(tx);
        let cancel = CancellationToken::new();
        // The request only sends when polled, so drive it on its own task.
        let asked = tokio::spawn(async move {
            handle
                .request(
                    "x".to_string(),
                    "high".to_string(),
                    "y".to_string(),
                    &cancel,
                )
                .await
        });
        let pending = rx.recv().await.expect("request reaches the front end");
        assert!(pending.responder.send(ApprovalDecision::AllowOnce).is_ok());
        assert_eq!(
            asked.await.expect("request task finished"),
            ApprovalDecision::AllowOnce
        );
    }

    #[test]
    fn grants_remember_a_tool_and_a_ceiling_separately() {
        let grants = Grants::new();
        assert!(!grants.allows_tool("scan.sqlmap"));
        assert_eq!(grants.ceiling(), None);
        assert_eq!(grants.summary(), None);

        grants.allow_tool("scan.sqlmap");
        grants.raise_ceiling("high");
        assert!(grants.allows_tool("scan.sqlmap"));
        assert!(!grants.allows_tool("tmpl.scan"));
        assert_eq!(grants.ceiling().as_deref(), Some("high"));
        assert_eq!(
            grants.summary().as_deref(),
            Some("ceiling high · tools scan.sqlmap")
        );

        // A clone shares the same set: the front end and the run see one state.
        let shared = grants.clone();
        shared.allow_tool("tmpl.scan");
        assert!(grants.allows_tool("tmpl.scan"));

        grants.clear();
        assert!(!grants.allows_tool("scan.sqlmap"));
        assert_eq!(grants.ceiling(), None);
    }

    #[test]
    fn allowing_a_ceiling_admits_the_call() {
        assert!(ApprovalDecision::AllowOnce.is_allowed());
        assert!(ApprovalDecision::AllowTool.is_allowed());
        assert!(ApprovalDecision::AllowCeiling.is_allowed());
        assert!(!ApprovalDecision::Deny.is_allowed());
    }

    /// A tool that answers the two optional trait questions, so the registry's
    /// collection rules can be checked without a wasm component.
    struct DeclaredTool {
        name: &'static str,
        safe: bool,
        section: Option<&'static str>,
    }

    impl Tool for DeclaredTool {
        fn name(&self) -> &str {
            self.name
        }

        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.to_string(),
                brief: None,
                description: String::new(),
                parameters: serde_json::json!({ "type": "object" }),
            }
        }

        fn concurrency_safe(&self) -> bool {
            self.safe
        }

        fn prompt_section(&self) -> Option<String> {
            self.section.map(str::to_string)
        }

        fn execute<'a>(
            &'a self,
            _arguments: &'a Value,
            _context: &'a ToolContext,
        ) -> ToolFuture<'a> {
            Box::pin(async { Ok(ToolOutput::ok("ok")) })
        }
    }

    #[test]
    fn the_registry_reports_declared_safety_and_sections() {
        let registry = ToolRegistry::new(vec![
            Box::new(DeclaredTool {
                name: "alone",
                safe: false,
                section: Some("<component_instructions>\na\n</component_instructions>"),
            }),
            Box::new(DeclaredTool {
                name: "together",
                safe: true,
                section: None,
            }),
            Box::new(DeclaredTool {
                name: "sibling",
                safe: true,
                section: Some("<component_instructions>\na\n</component_instructions>"),
            }),
        ]);
        assert!(!registry.concurrency_safe("alone"));
        assert!(registry.concurrency_safe("together"));
        // Unknown tools are not the registry's business to block.
        assert!(registry.concurrency_safe("nope"));
        // Two tools of one component report the same text: one copy survives.
        assert_eq!(
            registry.prompt_section().as_deref(),
            Some("<component_instructions>\na\n</component_instructions>")
        );
    }

    #[test]
    fn a_disabled_tool_does_not_inject_its_section() {
        let registry = ToolRegistry::new(vec![Box::new(DeclaredTool {
            name: "alone",
            safe: false,
            section: Some("<component_instructions>\na\n</component_instructions>"),
        })]);
        assert!(registry.prompt_section().is_some());
        assert!(registry.set_enabled("alone", false));
        assert!(registry.prompt_section().is_none());
    }

    #[tokio::test]
    async fn concurrent_writes_to_one_file_are_serialized() {
        let dir = crate::test_support::temp_dir("locks");
        let path = dir.join("a.txt");
        std::fs::write(&path, "start").unwrap();
        let context = ToolContext::new(dir.clone());
        let lock = context.file_lock(&path);
        assert!(Arc::ptr_eq(&lock, &context.file_lock(&path)));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let context = context.clone();
            let path = path.clone();
            handles.push(tokio::spawn(async move {
                let lock = context.file_lock(&path);
                let _guard = lock.lock().await;
                write_atomically(path, b"serialized".to_vec())
                    .await
                    .unwrap();
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "serialized");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn atomic_write_replaces_content() {
        let dir = crate::test_support::temp_dir("atomic");
        let path = dir.join("a.txt");
        std::fs::write(&path, "old").unwrap();
        write_atomically(path.clone(), b"new".to_vec())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The declaration cache is invalidated by every change, not just the ones
    /// that add or remove a tool: hiding one changes what the model sees.
    #[test]
    fn specs_are_rebuilt_after_a_change() {
        let registry = ToolRegistry::coding_agent();
        let before = registry.specs();
        assert!(!before.is_empty());
        let name = registry.names()[0].clone();

        assert!(registry.set_enabled(&name, false));
        let hidden = registry.specs();
        assert_eq!(hidden.len(), before.len() - 1);
        assert!(!hidden.iter().any(|spec| spec.name == name));

        assert!(registry.set_enabled(&name, true));
        assert_eq!(registry.specs().len(), before.len());
    }

    /// Read-only tools declare `Low` so `--allow-risk low` still lets them run;
    /// everything that writes or runs a command stays at the default `Medium`,
    /// which is what `--allow-risk` defaults to — so the gate changes nothing
    /// until the user asks for a stricter run.
    #[test]
    fn built_in_tools_declare_their_level() {
        use crate::risk::RiskLevel;
        let registry = ToolRegistry::coding_agent();
        for read_only in ["read", "grep", "find", "ls"] {
            assert_eq!(
                registry.risk_of(read_only),
                Some(RiskLevel::Low),
                "{read_only}"
            );
        }
        for mutating in ["write", "edit", "bash"] {
            assert_eq!(
                registry.risk_of(mutating),
                Some(RiskLevel::Medium),
                "{mutating}"
            );
        }
        assert_eq!(registry.risk_of("ask_question"), Some(RiskLevel::None));
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    fn apply(entries: &[&str]) -> (Vec<String>, Vec<String>) {
        let selection = ToolSelection::classify(entries.iter().map(|e| e.to_string()).collect());
        let (registry, warnings) = ToolRegistry::coding_agent()
            .select(&selection)
            .expect("selection applies");
        (registry.names(), warnings)
    }

    #[test]
    fn plain_patterns_replace_the_default_set() {
        let registry = ToolRegistry::coding_agent();
        let selection = ToolSelection::classify(vec!["read".to_string(), "grep".to_string()]);
        let (selected, _) = registry.select(&selection).unwrap();
        let mut names: Vec<String> = selected.names();
        names.sort_unstable();
        assert_eq!(names, vec!["grep", "read"]);
    }

    #[test]
    fn signs_add_and_remove_without_replacing() {
        let (names, warnings) = apply(&["-bash", "+grep"]);
        assert!(!names.contains(&"bash".to_string()));
        assert!(names.contains(&"grep".to_string()));
        assert!(warnings.is_empty());

        let (names, _) = apply(&["read", "grep", "-grep"]);
        assert_eq!(names, vec!["read"]);
    }

    #[test]
    fn glob_patterns_match_names() {
        let (mut names, _) = apply(&["*re*", "-*ad"]);
        names.sort_unstable();
        assert_eq!(names, vec!["grep"]);
    }

    #[test]
    fn unknown_plain_pattern_is_an_error() {
        let selection = ToolSelection::classify(vec!["nope".to_string()]);
        let error = match ToolRegistry::coding_agent().select(&selection) {
            Ok(_) => panic!("an unknown tool must fail"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("unknown tool: nope"));
    }

    #[test]
    fn disabling_hides_a_tool_from_specs_and_execution() {
        let registry = ToolRegistry::coding_agent();
        assert!(registry.set_enabled("read", false));
        assert!(!registry.set_enabled("missing", false));
        assert!(!registry.names().contains(&"read".to_string()));
        assert!(registry.all_names().contains(&"read".to_string()));
        assert!(registry.specs().iter().all(|spec| spec.name != "read"));
        assert!(registry.is_enabled("grep"));
        assert!(registry.set_enabled("read", true));
        assert!(registry.names().contains(&"read".to_string()));
    }

    #[test]
    fn removing_mcp_tools_keeps_the_rest() {
        let registry = ToolRegistry::coding_agent();
        let before = registry.names().len();
        assert_eq!(registry.remove("read"), 1);
        assert_eq!(registry.remove("read"), 0);
        assert_eq!(registry.names().len(), before - 1);
        assert_eq!(registry.remove_prefix("mcp__"), 0);
    }

    #[test]
    fn unmatched_signs_warn() {
        let (_, warnings) = apply(&["-nope", "+alsonope"]);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("alsonope"));
    }
}
