//! Tool declarations, execution context, and the registry the agent loop uses.

pub mod bash;
pub mod edit;
pub mod find;
pub mod glob;
pub mod grep;
pub mod ls;
pub mod read;
#[cfg(windows)]
pub mod powershell;
pub mod question;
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

use crate::ai::types::{Image, ToolSpec};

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
    pub responder: oneshot::Sender<bool>,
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
    pub async fn request(&self, tool: String, risk: String, summary: String) -> bool {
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
            return false;
        }
        response.await.unwrap_or(false)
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
}

impl ToolContext {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            file_locks: Arc::new(Mutex::new(HashMap::new())),
            approval: None,
            questions: None,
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

/// One callable tool.
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;

    fn spec(&self) -> ToolSpec;

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a>;
}

/// The tools available to one agent run.
///
/// The tool list is shared behind a lock so a running interface can enable or
/// disable tools and reconnect MCP servers without rebuilding the registry:
/// `specs` is read once per turn, and `execute` clones the tool it needs.
pub struct ToolRegistry {
    tools: Arc<Mutex<Vec<Arc<dyn Tool>>>>,
    hidden: Arc<Mutex<std::collections::BTreeSet<String>>>,
}

impl ToolRegistry {
    pub fn new(tools: Vec<Box<dyn Tool>>) -> Self {
        Self {
            tools: Arc::new(Mutex::new(tools.into_iter().map(Arc::from).collect())),
            hidden: Arc::new(Mutex::new(std::collections::BTreeSet::new())),
        }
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

    /// Names of the enabled tools.
    pub fn names(&self) -> Vec<String> {
        self.visible()
            .iter()
            .map(|tool| tool.name().to_string())
            .collect()
    }

    /// Names of every registered tool, including disabled ones.
    pub fn all_names(&self) -> Vec<String> {
        let tools = self.tools.lock().expect("tool registry lock");
        tools.iter().map(|tool| tool.name().to_string()).collect()
    }

    fn visible(&self) -> Vec<Arc<dyn Tool>> {
        let hidden = self.hidden.lock().expect("tool registry lock");
        let tools = self.tools.lock().expect("tool registry lock");
        tools
            .iter()
            .filter(|tool| !hidden.contains(tool.name()))
            .cloned()
            .collect()
    }

    /// Appends a tool. Callers are responsible for name uniqueness.
    pub fn push(&self, tool: Box<dyn Tool>) {
        self.tools
            .lock()
            .expect("tool registry lock")
            .push(Arc::from(tool));
    }

    /// Appends several tools.
    pub fn extend(&self, tools: Vec<Box<dyn Tool>>) {
        self.tools
            .lock()
            .expect("tool registry lock")
            .extend(tools.into_iter().map(Arc::from));
    }

    /// Removes tools by exact name; returns how many were removed.
    pub fn remove(&self, name: &str) -> usize {
        let mut tools = self.tools.lock().expect("tool registry lock");
        let before = tools.len();
        tools.retain(|tool| tool.name() != name);
        before - tools.len()
    }

    /// Removes every tool whose name starts with `prefix`.
    pub fn remove_prefix(&self, prefix: &str) -> usize {
        let mut tools = self.tools.lock().expect("tool registry lock");
        let before = tools.len();
        tools.retain(|tool| !tool.name().starts_with(prefix));
        before - tools.len()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.tools
            .lock()
            .expect("tool registry lock")
            .iter()
            .any(|tool| tool.name() == name)
    }

    /// Hides or shows a registered tool. Returns false for an unknown name.
    pub fn set_enabled(&self, name: &str, enabled: bool) -> bool {
        if !self.contains(name) {
            return false;
        }
        let mut hidden = self.hidden.lock().expect("tool registry lock");
        if enabled {
            hidden.remove(name);
        } else {
            hidden.insert(name.to_string());
        }
        true
    }

    pub fn is_enabled(&self, name: &str) -> bool {
        !self
            .hidden
            .lock()
            .expect("tool registry lock")
            .contains(name)
    }

    /// Keeps only tools whose provider name satisfies `keep`.
    pub fn retain(&self, keep: impl Fn(&str) -> bool) {
        self.tools
            .lock()
            .expect("tool registry lock")
            .retain(|tool| keep(tool.name()));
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

    /// Tool declarations sent to the model.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.visible().iter().map(|tool| tool.spec()).collect()
    }

    /// Runs a tool call. Unknown, disabled, and failing tools become error
    /// results, so the model always receives a tool result for every call.
    pub async fn execute(&self, name: &str, arguments: &Value, context: &ToolContext) -> ToolOutput {
        let tool = self
            .visible()
            .into_iter()
            .find(|tool| tool.name() == name);
        let Some(tool) = tool else {
            return ToolOutput::error(format!("Unknown tool: {name}"));
        };
        match tool.execute(arguments, context).await {
            Ok(output) => output,
            Err(error) => ToolOutput::error(format!("{error:#}")),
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
                write_atomically(path, b"serialized".to_vec()).await.unwrap();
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
        write_atomically(path.clone(), b"new".to_vec()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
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
