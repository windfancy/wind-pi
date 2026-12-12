//! TUI application state: transcript items, input editing, and key handling.

use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Wrap};
use tokio_util::sync::CancellationToken;

use crate::keybindings::{Action as KeyAction, KeyBindings};
use wind_pi_base::ai::types::{Message, Usage, now_millis};
use wind_pi_base::session::SessionSummary;
use wind_pi_base::settings::{Group, SettingKey, Settings, SettingsDraft};
use wind_pi_base::tools::{ApprovalDecision, ApprovalRequest, Grants, QuestionRequest};
use wind_pi_feat::agent::MessageQueue;
use wind_pi_feat::agent::summary::summarize_call;
use wind_pi_feat::resources::Resources;

use super::markdown;
use super::theme::Theme;

const COMMANDS: &[&str] = &[
    "/help",
    "/settings",
    "/config",
    "/model",
    "/models",
    "/thinking",
    "/theme",
    "/hotkeys",
    "/copy",
    "/reload",
    "/fork",
    "/scoped-models",
    "/compact",
    "/session",
    "/tree",
    "/tree-summary",
    "/clear",
    "/quit",
    "/exit",
    "/skills",
    "/mcp",
    "/tools",
    "/components",
    "/plusin",
    "/plan",
    "/goal",
    "/cd",
    "/trust",
    "/remember",
    "/memory",
];

const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

const HELP: &str = "\
Commands:
  /help    show this help
  /hotkeys show the active keys
  /copy    copy the last assistant message
  /reload  reload settings, resources, and theme from disk
  /trust   trust this folder and load its settings, skills, and templates
  /fork    fork from the latest user message
  /scoped-models [patterns]  limit Ctrl+P model cycling
  /settings open the settings panel (same as /config)
  /config  choose a configured model, its key, and the work dir (/settings is an alias)
  /model   open the model picker (/model <name|id> switches directly)
  /models  same picker, optionally prefiltered (/models <text>)
           Enter on a configured model applies its endpoint, key, and window;
           the last two rows add one from a preset or from the current values
  /thinking set the thinking level (/thinking <level>)
  /theme   set the theme (/theme <dark|light|none>)
  /compact summarize older context
Sessions:
  /session           this session: path, name, and the forms below
  /session list      recent sessions in this directory (10)
  /session resume    open the session picker (Up/Down, Enter)
  /session <id>      switch to that session (an id prefix is enough)
  /session continue  switch to the most recent other session
  /session new       start a new session
  /session rename <name>  name this session
  /session clone     copy this session into a new one
  /session export [path]  export as JSONL or HTML
  /session import <path>  import a session file
  /session share     upload as a secret GitHub gist
  /session instances other wind-pi processes writing here
Branches:
  /tree    open the session tree (Enter checkout); /tree <id> checks out directly
  /tree-summary <id>  check out an entry and summarize it into the context
  /fork [id]  branch from the latest user message or from an entry id
  /tools [on|off names]  list or enable/disable tools
  /components  list loaded WASM plugins and their tools
  /plusin load <dir>  load a plugin subdirectory
  /plusin unload <id> unload a loaded plugin
  /plan    show the plan this session is following, if any
  /goal [on|off|status]  run until the objective is met, re-planning on failure
  /mcp reload  reconnect MCP servers
  /trust [on|off]  show, grant, or revoke project trust
  /cd <dir>  change the working directory
  /skills  list loaded skills and prompt templates
  /mcp     list MCP servers, their tool counts, and errors
  /remember <text>  keep one fact for this project across sessions
  /memory  list remembered facts; /memory long|session|day|stats shows the other layers
           (/memory on|off, find <text>, note <text>, eval-now,
            edit <id> <text>, accept <id|all>, reject <id|all>, forget <id>;
            recall <text> also carries this session's summary and the recent
            day summaries into the next request)
  /skill:<name>  load a skill from <exe>/skills or .wind-pi/skills
  /<template> [args]  expand a prompt template (prompt-templates/*.md)
  !command run a shell command and add its output to the context
  /clear   clear the transcript (Ctrl+L)
  /exit    quit (Ctrl+C; /quit is an alias)

Keys:
  Enter send or steer the running turn, Esc abort a running turn
  Alt+Enter queue a follow-up, Alt+Up take the newest queued message back
  PageUp/PageDown scroll the transcript, Ctrl+Home/End jump to either end
  Pasting multi-line text joins it with spaces
  Ctrl+Up / Ctrl+Down scroll the transcript
  Ctrl+O toggles full tool output, Tab expands the transcript tools
  Ctrl+G opens the composed prompt in $VISUAL / $EDITOR
  Enter applies the highlighted completion when the menu is open";

const HOTKEYS: &str = "Keys:
  Enter send / apply completion
  Esc abort or close completion
  Tab apply completion / expand tools
  Ctrl+O expand tools
  Ctrl+P next model
  Ctrl+Shift+P previous model
  Shift+Tab next thinking level
  Ctrl+Up / Ctrl+Down scroll
  PageUp/PageDown scroll
  Ctrl+Home / Ctrl+End top / bottom
  Ctrl+L clear transcript
  Ctrl+G edit the prompt in $VISUAL / $EDITOR
  Ctrl+C abort / clear / quit";

/// One visible transcript entry.
#[derive(Debug, Clone)]
pub enum Item {
    User(String),
    Assistant {
        text: String,
        done: bool,
    },
    Tool {
        id: String,
        name: String,
        summary: String,
        args: String,
        result: Option<ToolOutcome>,
        detail: String,
    },
    Notice(String),
    Error(String),
}

/// The session tree: every entry with its depth, filter, and highlight.
#[derive(Debug, Default)]
pub struct TreeState {
    pub rows: Vec<wind_pi_base::session::TreeRow>,
    pub index: usize,
    pub filter: String,
}

impl TreeState {
    /// Rows whose id, kind, or summary contains the filter.
    pub fn filtered(&self) -> Vec<&wind_pi_base::session::TreeRow> {
        let needle = self.filter.to_ascii_lowercase();
        self.rows
            .iter()
            .filter(|row| {
                needle.is_empty()
                    || row.id.to_ascii_lowercase().contains(&needle)
                    || row.kind.contains(&needle)
                    || row.summary.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    /// The highlighted row.
    pub fn current(&self) -> Option<&wind_pi_base::session::TreeRow> {
        self.filtered().get(self.index).copied()
    }
}

/// 模型选择器的两种列表。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PickMode {
    /// `/models`：已配置模型，加上"从预设新建"与"自定义新建"两行动作。
    #[default]
    Profiles,
    /// "从预设新建"之后：内置模型目录。
    Presets,
}

/// 已配置模型列表里的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickItem {
    /// 选中这条已配置模型（模型、端点、Key、上下文整套生效）。
    Profile(String),
    /// 打开厂商预设列表，从内置模型里挑一条建配置。
    NewFromPreset,
    /// 打开设置面板，用一个新名字把当前这套值存成一条。
    NewCustom,
}

impl PickItem {
    pub fn label(&self) -> String {
        match self {
            PickItem::Profile(name) => name.clone(),
            PickItem::NewFromPreset => "+ 从预设新建…".to_string(),
            PickItem::NewCustom => "+ 自定义新建…".to_string(),
        }
    }
}

/// A searchable list of models; `filter` narrows it and `index` selects.
#[derive(Debug, Default)]
pub struct ModelPicker {
    pub mode: PickMode,
    pub filter: String,
    pub index: usize,
}

impl ModelPicker {
    /// Opens on the configured models; a fresh install has none, so it starts
    /// on the preset list instead of an empty menu.
    pub fn open(settings: &Settings, filter: &str) -> Self {
        let mode = if settings.model_profiles.is_empty() {
            PickMode::Presets
        } else {
            PickMode::Profiles
        };
        Self {
            mode,
            filter: filter.trim().to_string(),
            index: 0,
        }
    }

    /// 已配置模型（名字/模型名/端点/厂商命中过滤器），其后是两个动作行。
    pub fn items(&self, settings: &Settings) -> Vec<PickItem> {
        let needle = self.filter.to_ascii_lowercase();
        let mut items: Vec<PickItem> = settings
            .model_profiles
            .iter()
            .filter(|profile| {
                needle.is_empty()
                    || profile.name.to_ascii_lowercase().contains(&needle)
                    || profile.model.to_ascii_lowercase().contains(&needle)
                    || profile
                        .endpoint()
                        .is_some_and(|url| url.to_ascii_lowercase().contains(&needle))
                    || profile
                        .preset
                        .as_deref()
                        .is_some_and(|preset| preset.to_ascii_lowercase().contains(&needle))
            })
            .map(|profile| PickItem::Profile(profile.name.clone()))
            .collect();
        items.push(PickItem::NewFromPreset);
        items.push(PickItem::NewCustom);
        items
    }

    /// 预设列表：内置模型目录，按 id/provider 过滤。
    pub fn models(&self) -> Vec<&'static wind_pi_base::models::ModelInfo> {
        let needle = self.filter.to_ascii_lowercase();
        wind_pi_base::models::ModelCatalog::global()
            .models()
            .iter()
            .filter(|model| {
                needle.is_empty()
                    || model.id.to_ascii_lowercase().contains(&needle)
                    || model.provider.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    /// 当前列表长度，用于夹住光标。
    pub fn len(&self, settings: &Settings) -> usize {
        match self.mode {
            PickMode::Profiles => self.items(settings).len(),
            PickMode::Presets => self.models().len(),
        }
    }

    /// 已配置模型列表里高亮的那一行。
    pub fn current_item(&self, settings: &Settings) -> Option<PickItem> {
        self.items(settings).get(self.index).cloned()
    }

    /// 预设列表里高亮的那个模型。
    pub fn current_model(&self) -> Option<&'static wind_pi_base::models::ModelInfo> {
        self.models().get(self.index).copied()
    }
}

/// A question from the model waiting for the user's answer.
pub struct PendingQuestion {
    pub request: QuestionRequest,
    pub input: String,
}

/// How a tool call ended.
#[derive(Debug, Clone)]
pub struct ToolOutcome {
    pub ok: bool,
    pub elapsed: f64,
    pub summary: String,
}

/// What the agent task reports to the interface.
#[derive(Debug)]
pub enum UiEvent {
    TextDelta(String),
    ToolStart {
        id: String,
        name: String,
        summary: String,
        args: String,
    },
    ToolEnd {
        id: String,
        ok: bool,
        elapsed: f64,
        summary: String,
        detail: String,
    },
    AssistantMessage {
        usage: Usage,
        has_tool_calls: bool,
    },
    Notice(String),
    CompactionDone(Result<String, String>),
    ShellDone(Result<String, String>),
    SessionRestored(Result<RestoredSession, String>),
    ShareDone(Result<String, String>),
    ApprovalRequest(ApprovalRequest),
    QuestionRequest(QuestionRequest),
    PromptDone(Result<(), String>),
}

/// What the interface asks the event loop to do next.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Submit {
        text: String,
        images: Vec<wind_pi_base::ai::types::Image>,
    },
    Abort,
    Quit,
    SetName(String),
    NewSession,
    Compact,
    /// Hand the composed prompt to `$EDITOR` and take the result back.
    ExternalEditor,
    Shell(String),
    Export(Option<String>),
    Clone,
    Share,
    ResumeSession(PathBuf),
    Import(String),
    Checkout(String),
    DeleteSession(PathBuf),
    RenameSession {
        path: PathBuf,
        name: String,
    },
    CheckoutWithSummary(String),
    Resume,
    Reload,
    Fork,
    ForkAt(String),
    /// `/session list`: recent sessions for this directory.
    SessionList,
    /// `/session continue`: switch to the most recently used other session.
    SessionContinue,
    /// `/session <id>`: switch to the session whose id (or id prefix) matches.
    SessionSwitch(String),
    TrustState,
    SetTrust(bool),
    ListTools,
    SetTools {
        enabled: bool,
        names: Vec<String>,
    },
    ListComponents,
    ShowPlan,
    ListInstances,
    McpReload,
    /// `/plusin load <dir>` or `/plusin unload <id>`.
    Plugin(String),
    ChangeDir(String),
    OpenTree,
    /// `/remember <text>`: store one fact for this project.
    Remember(String),
    /// `/memory accept <id|all>`: move a staged candidate into the store.
    MemoryAccept(String),
    /// `/memory reject <id|all>`: drop a staged candidate.
    MemoryReject(String),
    /// `/memory forget <id>`: delete a stored fact.
    MemoryForget(String),
    /// `/memory edit <id> <text>`: reword a stored fact, keeping its id.
    MemoryEdit {
        id: String,
        text: String,
    },
    /// `/memory on|off`: inject and write facts, or stop doing both.
    MemorySetEnabled(bool),
    /// `/memory recall <text>`: search the layers and carry L1/L2 into the
    /// next prompt.
    RecallMemory(String),
    /// `/memory session edit` or `/memory day <date> edit`: edit one layer file.
    MemoryEditFile {
        path: PathBuf,
        /// L1 files are JSON; a malformed edit is refused instead of written.
        json: bool,
    },
    /// `/memory eval-now`: run the layered evaluator once, ignoring the mode.
    MemoryEvalNow,
}

/// What kind of completion is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Command,
    Argument,
    File,
}

/// Slash-command, command-argument, or file-path completion.
#[derive(Debug, Clone)]
pub struct Completion {
    pub items: Vec<String>,
    pub index: usize,
    pub kind: CompletionKind,
    pub command: Option<String>,
}

/// A session reloaded after a branch checkout.
#[derive(Debug, Clone)]
pub struct RestoredSession {
    pub messages: Vec<Message>,
    pub name: Option<String>,
    pub notice: String,
}

/// Session picker state for `/session resume`.
#[derive(Debug, Clone)]
pub struct ResumeState {
    pub sessions: Vec<SessionSummary>,
    pub index: usize,
    pub filter: String,
    pub renaming: Option<String>,
}

impl ResumeState {
    /// Sessions matching the current filter, in list order.
    pub fn filtered(&self) -> Vec<&SessionSummary> {
        let filter = self.filter.to_ascii_lowercase();
        self.sessions
            .iter()
            .filter(|session| {
                if filter.is_empty() {
                    return true;
                }
                let label = session.name.as_deref().unwrap_or(&session.id);
                label.to_ascii_lowercase().contains(&filter)
                    || session.id.to_ascii_lowercase().contains(&filter)
                    || session.label.to_ascii_lowercase().contains(&filter)
            })
            .collect()
    }

    fn current(&self) -> Option<&SessionSummary> {
        self.filtered().get(self.index).copied()
    }
}

/// The TUI state.
pub struct App {
    pub settings: Settings,
    pub theme: Theme,
    pub settings_path: PathBuf,
    pub settings_open: bool,
    /// Which page of the settings panel is open.
    pub settings_group: usize,
    /// Index into [`SettingKey::ALL`], not a row on the page.
    pub settings_field: usize,
    pub settings_draft: SettingsDraft,
    pub settings_error: Option<String>,
    pub cwd: PathBuf,
    pub input: Input,
    pub items: Vec<Item>,
    pub running: bool,
    pub follow: bool,
    pub scroll: u16,
    pub usage: Usage,
    pub run_started: Option<Instant>,
    pub should_quit: bool,
    pub cancel: Option<CancellationToken>,
    pub expand_tools: bool,
    pub session_path: Option<PathBuf>,
    pub session_name: Option<String>,
    pub resume: Option<ResumeState>,
    pub completion: Option<Completion>,
    /// High-risk tool calls waiting for an answer, oldest first.
    ///
    /// One slot dropped every earlier request when a turn issued several at
    /// once: the front end overwrote it, its responder was dropped, and the
    /// tool read that as a denial the user never gave.
    pub approvals: VecDeque<ApprovalRequest>,
    /// The head request is awaiting a second confirmation to raise the session
    /// risk ceiling; ordinary approvals never need one.
    pub ceiling_confirm: bool,
    /// Approvals already given for this session (tools and a raised ceiling).
    pub grants: Grants,
    /// A pending `ask_question` from the model.
    pub question: Option<PendingQuestion>,
    /// The task used to recall skills into the system prompt.
    ///
    /// Set on the first submission of a session: the prompt is built before
    /// any message exists, so that is the first moment a query is available.
    pub recall_query: Option<String>,
    /// Set by `/memory recall <text>`: the next prompt carries the L1/L2
    /// sections once, then this clears. L2 is not injected on ordinary turns —
    /// a daily summary is cheap per line but it is not free per request.
    pub recall_inject: bool,
    /// Steering and follow-up messages queued for the running turn.
    pub queue: MessageQueue,
    /// Skills and prompt templates loaded from disk.
    pub resources: Resources,
    /// Remembered facts; `disabled` keeps a `--no-memory` run from writing.
    pub memory: wind_pi_feat::memory::Memory,
    /// A searchable model list opened by `/model` and `/models`.
    pub model_picker: Option<ModelPicker>,
    /// MCP servers as loaded at startup, for `/mcp`.
    pub mcp: Vec<wind_pi_host::mcp::ServerReport>,
    /// The interactive session tree, when open.
    pub tree: Option<TreeState>,
    /// WASM components as loaded at startup, for `/components`.
    pub components: Vec<wind_pi_host::wasm::ComponentReport>,
    /// Configurable shortcut keys (defaults plus keybindings.json).
    keys: KeyBindings,
    pub tokens_per_second: Option<f64>,
    response_started: Option<Instant>,
    dirty: bool,
    /// A repaint is owed to the event loop.
    ///
    /// Kept apart from `dirty`: that flag means "the cached transcript lines
    /// are stale" and `lines()` clears it while rendering, so it cannot also
    /// answer "does the screen need another frame". Any change to something
    /// visible sets this, and the loop spends it (see `take_paint`), which is
    /// what lets a repaint be asked for without drawing one per event.
    needs_paint: bool,
    cached_lines: Vec<Line<'static>>,
    /// Wrapped line count of `cached_lines` at the width it was measured at.
    /// The renderer asks for it every frame, and measuring wraps the whole
    /// transcript, so a long session would otherwise re-measure per frame.
    count_cache: Option<(u16, usize)>,
}

impl App {
    pub fn new(settings: Settings, cwd: PathBuf, settings_path: PathBuf) -> Self {
        let theme = Theme::from_settings(&settings);
        Self {
            settings_draft: SettingsDraft::from(&settings),
            settings,
            theme,
            settings_path,
            settings_open: false,
            settings_group: 0,
            settings_field: 0,
            settings_error: None,
            cwd,
            input: Input::default(),
            items: Vec::new(),
            running: false,
            follow: true,
            scroll: 0,
            usage: Usage::default(),
            run_started: None,
            should_quit: false,
            cancel: None,
            expand_tools: false,
            session_path: None,
            session_name: None,
            resume: None,
            completion: None,
            approvals: VecDeque::new(),
            ceiling_confirm: false,
            grants: Grants::new(),
            question: None,
            recall_query: None,
            recall_inject: false,
            queue: MessageQueue::new(),
            resources: Resources::default(),
            memory: wind_pi_feat::memory::Memory::disabled(),
            model_picker: None,
            mcp: Vec::new(),
            tree: None,
            components: Vec::new(),
            keys: KeyBindings::defaults(),
            tokens_per_second: None,
            response_started: None,
            dirty: true,
            needs_paint: true,
            cached_lines: Vec::new(),
            count_cache: None,
        }
    }

    /// Handles one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        if let Some(approval) = self.approvals.pop_front() {
            // Raising the ceiling for the whole session is one key away from
            // allowing a single call, so it asks a second time.
            if self.ceiling_confirm {
                match key.code {
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        self.grants.raise_ceiling(&approval.risk);
                        self.ceiling_confirm = false;
                        let _ = approval.responder.send(ApprovalDecision::AllowCeiling);
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                        // Back to the ordinary panel, not a denial.
                        self.ceiling_confirm = false;
                        self.approvals.push_front(approval);
                    }
                    _ => self.approvals.push_front(approval),
                }
                return Action::None;
            }
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    let _ = approval.responder.send(ApprovalDecision::AllowOnce);
                }
                KeyCode::Char('o') | KeyCode::Char('O') => {
                    self.grants.allow_tool(&approval.tool);
                    let _ = approval.responder.send(ApprovalDecision::AllowTool);
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.ceiling_confirm = true;
                    self.approvals.push_front(approval);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    let _ = approval.responder.send(ApprovalDecision::Deny);
                }
                _ => self.approvals.push_front(approval),
            }
            return Action::None;
        }
        if self.question.is_some() {
            return self.handle_question_key(key);
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.settings_open {
            return self.handle_settings_key(key);
        }
        if self.resume.is_some() {
            return self.handle_resume_key(key);
        }
        if self.model_picker.is_some() {
            return self.handle_model_picker_key(key);
        }
        if self.tree.is_some() {
            return self.handle_tree_key(key);
        }
        if self.completion.is_some() {
            match key.code {
                KeyCode::Esc => {
                    self.completion = None;
                    return Action::None;
                }
                KeyCode::Up => {
                    if let Some(completion) = &mut self.completion {
                        completion.index = completion.index.saturating_sub(1);
                    }
                    return Action::None;
                }
                KeyCode::Down => {
                    if let Some(completion) = &mut self.completion {
                        completion.index =
                            (completion.index + 1).min(completion.items.len().saturating_sub(1));
                    }
                    return Action::None;
                }
                KeyCode::Enter => {
                    self.apply_completion();
                    return Action::None;
                }
                KeyCode::Tab => {
                    self.apply_completion();
                    return Action::None;
                }
                _ => {}
            }
        }
        let bound_command = self.keys.command(&key);
        match key.code {
            _ if self.keys.matches(KeyAction::ModelBackward, &key) => {
                self.cycle_model(false);
                Action::None
            }
            _ if self.keys.matches(KeyAction::ModelForward, &key) => {
                self.cycle_model(true);
                Action::None
            }
            _ if self.keys.matches(KeyAction::ThinkingCycle, &key) => {
                self.cycle_thinking();
                Action::None
            }
            KeyCode::Char('c') | KeyCode::Char('C') if control => {
                if self.running {
                    Action::Abort
                } else if !self.input.is_empty() {
                    self.input.clear();
                    Action::None
                } else {
                    self.should_quit = true;
                    Action::Quit
                }
            }
            _ if self.keys.matches(KeyAction::Quit, &key) => {
                if self.input.is_empty() {
                    self.should_quit = true;
                    Action::Quit
                } else {
                    Action::None
                }
            }
            _ if self.keys.matches(KeyAction::TranscriptClear, &key) => {
                self.items.clear();
                self.mark_dirty();
                Action::None
            }
            _ if self.keys.matches(KeyAction::ToolsExpand, &key) => {
                self.expand_tools = !self.expand_tools;
                self.mark_dirty();
                Action::None
            }
            _ if self.keys.matches(KeyAction::ExternalEditor, &key) => {
                // The arm sits with the other actions, above character input:
                // a prompt being composed is exactly when this is useful, so it
                // must not be swallowed as a literal `ctrl+g`.
                Action::ExternalEditor
            }
            KeyCode::Tab => {
                self.expand_tools = !self.expand_tools;
                self.mark_dirty();
                Action::None
            }
            _ if self.keys.matches(KeyAction::Interrupt, &key) => {
                if self.running {
                    Action::Abort
                } else {
                    self.input.clear();
                    Action::None
                }
            }
            KeyCode::Char('j') | KeyCode::Char('J') if control => {
                self.input.insert_newline();
                Action::None
            }
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL) =>
            {
                self.input.insert_newline();
                Action::None
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) && self.running => {
                self.enqueue_message(true);
                Action::None
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => {
                self.input.insert_newline();
                Action::None
            }
            KeyCode::Enter => {
                if self.running {
                    self.enqueue_message(false);
                    return Action::None;
                }
                if self.input.is_empty() {
                    return Action::None;
                }
                let preview = self.input.text();
                if self.settings.api_key.trim().is_empty()
                    && !preview.starts_with('/')
                    && !preview.starts_with('!')
                {
                    self.open_settings();
                    self.settings_field = 2;
                    self.settings_error =
                        Some("Set an API key in this panel, then press Enter.".to_string());
                    return Action::None;
                }
                let text = self.input.take();
                self.submit(text)
            }
            KeyCode::Backspace => {
                self.input.backspace();
                self.update_completion();
                Action::None
            }
            KeyCode::Delete => {
                self.input.delete();
                self.update_completion();
                Action::None
            }
            KeyCode::Left => {
                self.input.move_left();
                Action::None
            }
            KeyCode::Right => {
                self.input.move_right();
                Action::None
            }
            KeyCode::Home if control => {
                self.scroll_to_top();
                Action::None
            }
            KeyCode::End if control => {
                self.scroll_to_bottom();
                Action::None
            }
            KeyCode::Home => {
                self.input.home();
                Action::None
            }
            KeyCode::End => {
                self.input.end();
                Action::None
            }
            _ if self.keys.matches(KeyAction::QueueTakeBack, &key) => {
                self.take_back_queued();
                Action::None
            }
            _ if self.keys.matches(KeyAction::ScrollLineUp, &key) => {
                self.scroll_up(3);
                Action::None
            }
            _ if self.keys.matches(KeyAction::ScrollLineDown, &key) => {
                self.scroll_down(3);
                Action::None
            }
            KeyCode::Up => {
                self.input.move_up();
                Action::None
            }
            KeyCode::Down => {
                self.input.move_down();
                Action::None
            }
            _ if self.keys.matches(KeyAction::ScrollPageUp, &key) => {
                self.scroll_up(10);
                Action::None
            }
            _ if self.keys.matches(KeyAction::ScrollPageDown, &key) => {
                self.scroll_down(10);
                Action::None
            }
            // A command bound to a key runs before character input: a binding
            // on a plain character must reach the command, not the editor.
            _ if bound_command.is_some() => {
                match bound_command.and_then(crate::keybindings::command_line) {
                    Some(line) => self.submit(line.to_string()),
                    None => Action::None,
                }
            }
            // Character input comes last: a binding the user moved onto a plain
            // character (`k` for line-up, say) has to reach its action, and an
            // arm above it would turn every such keystroke into text.
            KeyCode::Char(character) if !control => {
                self.input.insert_char(character);
                self.update_completion();
                Action::None
            }
            _ => Action::None,
        }
    }

    /// Inserts pasted text into the active editor: the settings field while the
    /// panel is open, otherwise the prompt. Newlines become spaces.
    pub fn handle_paste(&mut self, text: &str) {
        if self.settings_open {
            let single_line = text.replace(['\r', '\n'], " ");
            self.settings_draft
                .field_mut(self.settings_field)
                .push_str(single_line.trim_end());
        } else {
            self.input.insert_str(&text.replace("\r\n", "\n"));
        }
    }

    /// Handles a slash command or starts a run.
    fn submit(&mut self, text: String) -> Action {
        self.completion = None;
        let text = text.trim().to_string();
        if text.is_empty() {
            return Action::None;
        }
        match text.as_str() {
            "/exit" | "/quit" => {
                self.should_quit = true;
                return Action::Quit;
            }
            "/clear" => {
                self.items.clear();
                self.mark_dirty();
                return Action::None;
            }
            "/help" => {
                self.items.push(Item::Notice(HELP.to_string()));
                self.mark_dirty();
                return Action::None;
            }
            "/config" | "/settings" => {
                self.open_settings();
                return Action::None;
            }
            "/model" => {
                self.model_picker = Some(ModelPicker::open(&self.settings, ""));
                self.mark_dirty();
                return Action::None;
            }
            "/theme" => {
                let name = self.settings.theme.as_deref().unwrap_or("dark");
                let names = Theme::names().join(", ");
                self.items
                    .push(Item::Notice(format!("theme: {name} ({names})")));
                self.mark_dirty();
                return Action::None;
            }
            "/thinking" => {
                let level = self.settings.thinking.as_deref().unwrap_or("off");
                self.items
                    .push(Item::Notice(format!("thinking level: {level}")));
                self.mark_dirty();
                return Action::None;
            }
            "/session" => {
                self.push_session_help();
                return Action::None;
            }
            "/compact" => return Action::Compact,
            "/tree-summary" => {
                self.push_notice("usage: /tree-summary <id>".to_string());
                return Action::None;
            }
            "/models" => {
                self.model_picker = Some(ModelPicker::open(&self.settings, ""));
                self.mark_dirty();
                return Action::None;
            }
            "/skills" => {
                let mut lines = vec!["Skills:".to_string()];
                if self.resources.skills().next().is_none() {
                    lines.push(
                        "  none found; add <config>/skills/<name>/SKILL.md or .wind-pi/skills/"
                            .to_string(),
                    );
                }
                for skill in self.resources.skills() {
                    let description = if skill.description.is_empty() {
                        "(no description)"
                    } else {
                        skill.description.as_str()
                    };
                    lines.push(format!("  /skill:{}  {description}", skill.name));
                }
                let templates = self
                    .resources
                    .templates()
                    .map(|template| format!("/{}", template.name))
                    .collect::<Vec<_>>();
                lines.push(String::new());
                lines.push(format!(
                    "Prompt templates: {}",
                    if templates.is_empty() {
                        "none found".to_string()
                    } else {
                        templates.join(", ")
                    }
                ));
                self.items.push(Item::Notice(lines.join(
                    "
",
                )));
                self.mark_dirty();
                return Action::None;
            }
            "/mcp reload" => return Action::McpReload,
            "/plusin" => {
                self.push_notice("usage: /plusin load <dir> | /plusin unload <id|dir>".to_string());
                return Action::None;
            }
            "/mcp" => {
                let mut lines = vec!["MCP servers:".to_string()];
                if self.mcp.is_empty() {
                    lines.push(
                        "  none configured; add mcpServers to <config>/mcp.json or .wind-pi/mcp.json"
                            .to_string(),
                    );
                }
                for server in &self.mcp {
                    let state = if !server.enabled {
                        "disabled".to_string()
                    } else if let Some(error) = &server.error {
                        format!("error: {error}")
                    } else {
                        format!("{} tool(s)", server.tools)
                    };
                    lines.push(format!("  {:<20} {state}", server.name));
                }
                lines.push("  disable a server with \"enabled\": false and restart".to_string());
                self.items.push(Item::Notice(lines.join(
                    "
",
                )));
                self.mark_dirty();
                return Action::None;
            }
            "/tree" => return Action::OpenTree,
            "/cd" => {
                self.push_notice("usage: /cd <dir>".to_string());
                return Action::None;
            }
            "/tools" => return Action::ListTools,
            "/plan" => return Action::ShowPlan,
            "/goal" => {
                let next = !self.settings.goal_enabled.unwrap_or(false);
                self.set_goal_mode(next);
                return Action::None;
            }
            "/memory" => {
                let lines = self.long_term_report();
                self.items.push(Item::Notice(lines.join("\n")));
                self.mark_dirty();
                return Action::None;
            }
            "/remember" => {
                self.push_notice("usage: /remember <text>".to_string());
                return Action::None;
            }
            "/components" => return Action::ListComponents,
            "/trust" => return Action::TrustState,
            "/copy" => {
                match self.last_assistant_text() {
                    Some(text) => match copy_to_clipboard(&text) {
                        Ok(()) => {
                            self.push_notice(format!("copied {} chars", text.chars().count()))
                        }
                        Err(error) => self.push_error(error),
                    },
                    None => self.push_notice("no assistant message to copy"),
                }
                return Action::None;
            }
            "/reload" => return Action::Reload,
            "/fork" => return Action::Fork,
            "/scoped-models" => {
                let current = match &self.settings.scoped_models {
                    Some(models) if !models.is_empty() => models.join(", "),
                    _ => "all known models".to_string(),
                };
                self.push_notice(format!("scoped models: {current}"));
                return Action::None;
            }
            "/hotkeys" => {
                let mut text = String::from(
                    "Active keys (from keybindings.json):
",
                );
                text.push_str(&self.keys.describe().join(
                    "
",
                ));
                text.push_str(
                    "

",
                );
                text.push_str(HOTKEYS);
                self.items.push(Item::Notice(text));
                self.mark_dirty();
                return Action::None;
            }
            _ => {}
        }
        if let Some(filter) = text.strip_prefix("/models ") {
            self.model_picker = Some(ModelPicker::open(&self.settings, filter));
            self.mark_dirty();
            return Action::None;
        }
        if let Some(patterns) = text.strip_prefix("/scoped-models ") {
            let patterns: Vec<String> = patterns
                .split(',')
                .map(str::trim)
                .filter(|pattern| !pattern.is_empty())
                .map(str::to_string)
                .collect();
            self.settings.scoped_models = if patterns.is_empty()
                || patterns
                    .iter()
                    .any(|pattern| pattern.eq_ignore_ascii_case("all"))
            {
                None
            } else {
                Some(patterns.clone())
            };
            self.settings_draft = SettingsDraft::from(&self.settings);
            self.save_settings();
            self.push_notice(if patterns.is_empty() {
                "scoped models: all".to_string()
            } else {
                format!("scoped models: {}", patterns.join(", "))
            });
            return Action::None;
        }
        if let Some(arg) = text.strip_prefix("/plusin ") {
            let arg = arg.trim();
            if arg.is_empty() || !(arg.starts_with("load ") || arg.starts_with("unload ")) {
                self.push_notice("usage: /plusin load <dir> | /plusin unload <id|dir>".to_string());
                return Action::None;
            }
            return Action::Plugin(arg.to_string());
        }
        if let Some(rest) = text.strip_prefix("/goal ") {
            return match rest.trim() {
                "on" => {
                    self.set_goal_mode(true);
                    Action::None
                }
                "off" => {
                    self.set_goal_mode(false);
                    Action::None
                }
                "status" | "" => {
                    self.push_notice(self.goal_status_line());
                    Action::None
                }
                _ => {
                    self.push_notice("usage: /goal [on|off|status]".to_string());
                    Action::None
                }
            };
        }
        if let Some(rest) = text.strip_prefix("/session ") {
            return self.session_command(rest);
        }
        if let Some(fact) = text.strip_prefix("/remember ") {
            return Action::Remember(fact.trim().to_string());
        }
        if let Some(rest) = text.strip_prefix("/memory ") {
            let rest = rest.trim();
            let (command, argument) = match rest.split_once(' ') {
                Some((command, argument)) => (command, argument.trim()),
                None => (rest, ""),
            };
            return match (command, argument) {
                ("long", "") | ("list", "") => {
                    let lines = self.long_term_report();
                    self.items.push(Item::Notice(lines.join("\n")));
                    self.mark_dirty();
                    Action::None
                }
                ("session", "") => {
                    let lines = self.session_memory_report();
                    self.items.push(Item::Notice(lines.join("\n")));
                    self.mark_dirty();
                    Action::None
                }
                ("session", "edit") => {
                    let paths = self.memory_paths();
                    let id = self.memory_session_id();
                    if !wind_pi_feat::memory::store::session_path(&paths, &id).exists() {
                        self.push_notice(
                            "no session summary yet; finish one task and it appears".to_string(),
                        );
                        return Action::None;
                    }
                    Action::MemoryEditFile {
                        path: wind_pi_feat::memory::store::session_path(&paths, &id),
                        json: true,
                    }
                }
                ("day", rest) => {
                    let (date, action) = match rest.split_once(' ') {
                        Some((date, action)) => (date, action.trim()),
                        None => (rest, ""),
                    };
                    let date = if date.trim().is_empty() {
                        super::local_day()
                    } else {
                        date.trim().to_string()
                    };
                    match action {
                        "" => {
                            let lines = self.day_memory_report(&date);
                            self.items.push(Item::Notice(lines.join("\n")));
                            self.mark_dirty();
                            Action::None
                        }
                        "edit" => {
                            let paths = self.memory_paths();
                            Action::MemoryEditFile {
                                path: wind_pi_feat::memory::store::day_path(&paths, &date),
                                json: false,
                            }
                        }
                        _ => {
                            self.push_notice("usage: /memory day [YYYY-MM-DD] [edit]".to_string());
                            Action::None
                        }
                    }
                }
                ("stats", "") => {
                    let lines = self.memory_stats_report();
                    self.items.push(Item::Notice(lines.join("\n")));
                    self.mark_dirty();
                    Action::None
                }
                ("recall", needle) => {
                    if needle.is_empty() {
                        self.push_notice("usage: /memory recall <text>".to_string());
                        return Action::None;
                    }
                    let lines = self.memory_recall_report(needle);
                    self.items.push(Item::Notice(lines.join("\n")));
                    self.mark_dirty();
                    // Recall is also the only door L1/L2 come through: the
                    // next prompt carries the session summary and the day
                    // summaries, then the door closes again.
                    Action::RecallMemory(needle.to_string())
                }
                ("note", text) => {
                    let text = text.trim();
                    if text.is_empty() {
                        self.push_notice("usage: /memory note <text>".to_string());
                        return Action::None;
                    }
                    match self.note_today(text) {
                        Ok(path) => {
                            self.push_notice(format!("noted in {}", path.display()));
                        }
                        Err(error) => self.push_error(error),
                    }
                    Action::None
                }
                ("eval-now", "") => Action::MemoryEvalNow,
                ("pending", "") => {
                    let mut lines = vec!["Pending memory candidates:".to_string()];
                    if self.memory.pending().is_empty() {
                        lines.push("  none".to_string());
                    }
                    for entry in self.memory.pending() {
                        lines.push(format!(
                            "    {}  {}",
                            entry.line(),
                            if entry.source.is_empty() {
                                ""
                            } else {
                                entry.source.as_str()
                            }
                        ));
                    }
                    if !self.memory.pending().is_empty() {
                        lines.push(
                            "  /memory accept <id|all> to keep, /memory reject <id|all> to drop"
                                .to_string(),
                        );
                    }
                    self.items.push(Item::Notice(lines.join("\n")));
                    self.mark_dirty();
                    Action::None
                }
                ("accept", "") | ("reject", "") | ("forget", "") => {
                    self.push_notice(format!("usage: /memory {command} <id|all>"));
                    Action::None
                }
                ("accept", id) => Action::MemoryAccept(id.to_string()),
                ("reject", id) => Action::MemoryReject(id.to_string()),
                ("forget", id) => Action::MemoryForget(id.to_string()),
                ("on", "") => Action::MemorySetEnabled(true),
                ("off", "") => Action::MemorySetEnabled(false),
                ("find", needle) => {
                    if needle.is_empty() {
                        self.push_notice("usage: /memory find <text>".to_string());
                        return Action::None;
                    }
                    let mut lines = vec![format!("Memory matching {needle:?}:")];
                    let matches = self.memory.find(needle);
                    if matches.is_empty() {
                        lines.push("  none".to_string());
                    }
                    let now = wind_pi_base::types::now_millis();
                    for entry in matches {
                        lines.push(format!(
                            "    {}  {}  unused {}d",
                            entry.line(),
                            entry.scope.as_str(),
                            entry.unused_days(now)
                        ));
                    }
                    self.items.push(Item::Notice(lines.join("\n")));
                    self.mark_dirty();
                    Action::None
                }
                ("edit", rest) => match rest.split_once(' ') {
                    Some((id, text)) if !text.trim().is_empty() => Action::MemoryEdit {
                        id: id.to_string(),
                        text: text.trim().to_string(),
                    },
                    _ => {
                        self.push_notice("usage: /memory edit <id> <text>".to_string());
                        Action::None
                    }
                },
                _ => {
                    self.push_notice(
                        "usage: /memory [long|session [edit]|day [YYYY-MM-DD] [edit]|stats|recall <text>|note <text>|eval-now|pending|on|off|find <text>|edit <id> <text>|accept <id|all>|reject <id|all>|forget <id>]"
                            .to_string(),
                    );
                    Action::None
                }
            };
        }
        if let Some(rest) = text.strip_prefix("/tools ") {
            let (enabled, rest) = if let Some(names) = rest.strip_prefix("off ") {
                (false, names)
            } else if let Some(names) = rest.strip_prefix("on ") {
                (true, names)
            } else {
                self.push_notice("usage: /tools [on|off <names>]".to_string());
                return Action::None;
            };
            let names: Vec<String> = rest
                .split(|character: char| character == ',' || character.is_whitespace())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect();
            if names.is_empty() {
                self.push_notice("usage: /tools [on|off <names>]".to_string());
                return Action::None;
            }
            return Action::SetTools { enabled, names };
        }
        if let Some(state) = text.strip_prefix("/trust ") {
            return match state.trim() {
                "on" | "approve" | "yes" => Action::SetTrust(true),
                "off" | "revoke" | "no" => Action::SetTrust(false),
                _ => {
                    self.push_notice("usage: /trust [on|off]".to_string());
                    Action::None
                }
            };
        }
        if let Some(dir) = text.strip_prefix("/cd ") {
            return Action::ChangeDir(dir.trim().to_string());
        }
        if let Some(id) = text.strip_prefix("/fork ") {
            return Action::ForkAt(id.trim().to_string());
        }
        if let Some(id) = text.strip_prefix("/tree-summary ") {
            return Action::CheckoutWithSummary(id.trim().to_string());
        }
        if let Some(id) = text.strip_prefix("/tree ") {
            return Action::Checkout(id.trim().to_string());
        }
        if let Some(command) = text.strip_prefix('!') {
            return Action::Shell(command.trim().to_string());
        }
        if let Some(model) = text.strip_prefix("/model ") {
            self.switch_model(model.trim());
            return Action::None;
        }
        if let Some(level) = text.strip_prefix("/thinking ") {
            self.switch_thinking(level.trim());
            return Action::None;
        }
        if let Some(name) = text.strip_prefix("/theme ") {
            self.switch_theme(name.trim());
            return Action::None;
        }
        if let Some(name) = text.strip_prefix("/skill:") {
            let name = name.trim();
            let Some(skill) = self.resources.skill(name) else {
                self.push_error(format!("unknown skill: {name}"));
                return Action::None;
            };
            let body = skill.body.clone();
            let label = skill.name.clone();
            self.push_notice(format!("skill loaded: {label}"));
            return self.start_prompt(body);
        }
        if let Some(rest) = text.strip_prefix('/') {
            let (name, args) = match rest.split_once(char::is_whitespace) {
                Some((name, args)) => (name, args.trim()),
                None => (rest, ""),
            };
            if let Some(template) = self.resources.template(name) {
                let cwd = self.cwd.to_string_lossy().into_owned();
                let body = template.expand(&cwd, args, "");
                self.push_notice(format!("template: {name}"));
                return self.start_prompt(body);
            }
        }
        if let Some(hint) = moved_to_session(&text) {
            self.push_notice(hint);
            return Action::None;
        }
        if text.starts_with('/') && !text.contains(char::is_whitespace) {
            self.items
                .push(Item::Notice(format!("unknown command: {text}. Try /help.")));
            return Action::None;
        }

        self.start_prompt(text)
    }

    /// Expands `@path` references and starts a run from `text`.
    fn start_prompt(&mut self, text: String) -> Action {
        let input = wind_pi_base::input::expand(&self.cwd, &text);
        self.items.push(Item::User(text));
        self.mark_dirty();
        self.running = true;
        self.run_started = Some(Instant::now());
        self.response_started = Some(Instant::now());
        self.tokens_per_second = None;
        self.follow = true;
        Action::Submit {
            text: input.text,
            images: input.images,
        }
    }

    /// Built-in commands plus the loaded skills and prompt templates.
    fn command_candidates(&self) -> Vec<String> {
        let mut names: Vec<String> = COMMANDS.iter().map(|command| command.to_string()).collect();
        names.extend(self.resources.command_names());
        names
    }

    /// Applies an event from the agent task.
    pub fn handle_ui_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::TextDelta(delta) => self.push_text(&delta),
            UiEvent::ToolStart {
                id,
                name,
                summary,
                args,
            } => {
                self.items.push(Item::Tool {
                    id,
                    name,
                    summary,
                    args,
                    result: None,
                    detail: String::new(),
                });
                self.mark_dirty();
            }
            UiEvent::ToolEnd {
                id,
                ok,
                elapsed,
                summary,
                detail,
            } => {
                self.finish_tool(
                    &id,
                    ToolOutcome {
                        ok,
                        elapsed,
                        summary,
                    },
                    detail,
                );
            }
            UiEvent::AssistantMessage {
                usage,
                has_tool_calls,
            } => {
                if usage.total() > 0 {
                    self.usage = usage;
                }
                if let Some(started) = self.response_started.take() {
                    let seconds = started.elapsed().as_secs_f64();
                    if usage.output > 0 && seconds > 0.05 {
                        self.tokens_per_second = Some(usage.output as f64 / seconds);
                    }
                }
                if !has_tool_calls {
                    self.finish_assistant();
                } else {
                    // The footer's token and speed readouts moved; without a
                    // repaint request they would wait for the next event that
                    // happens to ask for one.
                    self.mark_dirty();
                }
            }
            UiEvent::Notice(message) => {
                self.items.push(Item::Notice(message));
                self.mark_dirty();
            }
            UiEvent::CompactionDone(result) => {
                self.running = false;
                self.run_started = None;
                match result {
                    Ok(message) => self.items.push(Item::Notice(message)),
                    Err(message) => self.items.push(Item::Error(message)),
                }
                self.mark_dirty();
            }
            UiEvent::ShellDone(result) => {
                self.running = false;
                self.run_started = None;
                match result {
                    Ok(output) => {
                        if !output.trim().is_empty() {
                            self.items.push(Item::Notice(output));
                        }
                    }
                    Err(error) => self.items.push(Item::Error(error)),
                }
                self.mark_dirty();
            }
            UiEvent::SessionRestored(result) => {
                self.running = false;
                self.run_started = None;
                match result {
                    Ok(restored) => {
                        self.restore_transcript(&restored.messages);
                        self.session_name = restored.name;
                        self.items.push(Item::Notice(restored.notice));
                    }
                    Err(message) => self.items.push(Item::Error(message)),
                }
                self.mark_dirty();
            }
            UiEvent::ShareDone(result) => {
                self.running = false;
                self.run_started = None;
                match result {
                    Ok(url) => self.items.push(Item::Notice(format!("shared: {url}"))),
                    Err(message) => self.items.push(Item::Error(message)),
                }
                self.mark_dirty();
            }
            UiEvent::ApprovalRequest(request) => {
                self.approvals.push_back(request);
                self.mark_dirty();
            }
            UiEvent::QuestionRequest(request) => {
                self.question = Some(PendingQuestion {
                    request,
                    input: String::new(),
                });
                self.mark_dirty();
            }
            UiEvent::PromptDone(result) => {
                self.deny_pending_approvals();
                self.answer_question(None);
                self.running = false;
                self.cancel = None;
                self.run_started = None;
                self.finish_assistant();
                match result {
                    Ok(()) => {}
                    Err(message) if message == "aborted" => {
                        self.items.push(Item::Notice("aborted".to_string()));
                    }
                    Err(message) => self.items.push(Item::Error(message)),
                }
                self.mark_dirty();
                self.follow = true;
            }
        }
    }

    /// Replaces the transcript and session display after `/session new`.
    pub fn reset_transcript(&mut self, session_path: Option<PathBuf>, name: Option<String>) {
        self.items.clear();
        self.usage = Usage::default();
        self.tokens_per_second = None;
        self.response_started = None;
        // Grants are session-scoped: a new session starts from `--allow-risk`.
        self.grants.clear();
        self.ceiling_confirm = false;
        self.session_path = session_path;
        self.session_name = name;
        self.mark_dirty();
    }

    /// Replaces the shortcut table from keybindings.json.
    pub fn set_keybindings(&mut self, keys: KeyBindings) {
        self.keys = keys;
    }

    /// Replaces the loaded skills and prompt templates (`/reload`).
    pub fn set_resources(&mut self, resources: Resources) {
        self.resources = resources;
        self.mark_dirty();
    }

    /// Replaces the loaded memory store (startup, `/reload`, `/cd`).
    pub fn set_memory(&mut self, memory: wind_pi_feat::memory::Memory) {
        self.memory = memory;
        self.mark_dirty();
    }

    /// One word for the `/memory` header: the state the next prompt will see.
    fn memory_state(&self) -> &'static str {
        if self.memory.is_locked_off() {
            "off for this run (--no-memory)"
        } else if self.memory.is_disabled() {
            "off"
        } else {
            "on"
        }
    }

    /// Paths of this project's layered store (`memory/` beside the checkout).
    fn memory_paths(&self) -> wind_pi_feat::memory::MemoryPaths {
        wind_pi_feat::memory::MemoryPaths::for_cwd(&self.cwd)
    }

    /// The L1 file stem for the session currently open.
    fn memory_session_id(&self) -> String {
        self.session_path
            .as_ref()
            .and_then(|path| path.file_stem())
            .and_then(|stem| stem.to_str())
            .unwrap_or("unsaved")
            .to_string()
    }

    /// `/memory` and `/memory long`: every stored fact, with ids and ages.
    fn long_term_report(&self) -> Vec<String> {
        let mut lines = vec![format!("Memory: {}", self.memory_state())];
        if self.memory.is_locked_off() {
            lines.push("  --no-memory: nothing is read or written this run".to_string());
        } else if self.memory.can_enable() && !self.memory.is_loaded() {
            lines.push("  /memory on loads this project's facts and injects them".to_string());
        } else if !self.memory.can_enable() {
            lines.push("  no store is configured for this run".to_string());
        }
        lines.push(format!("  stored: {}", self.memory.entries().len()));
        let now = wind_pi_base::types::now_millis();
        for entry in self.memory.entries() {
            lines.push(format!(
                "    {}  {}  ({})  unused {}d",
                entry.line(),
                entry.scope.as_str(),
                if entry.source.is_empty() {
                    "unknown source"
                } else {
                    entry.source.as_str()
                },
                entry.unused_days(now)
            ));
        }
        if !self.memory.pending().is_empty() {
            lines.push(format!("  pending review: {}", self.memory.pending().len()));
            lines.push("    /memory accept <id|all> or /memory reject <id|all>".to_string());
        }
        lines.push("  /remember <text> keeps a fact; /memory forget <id> drops one".to_string());
        lines.push("  /memory on|off switches the store for this session".to_string());
        lines.push("  /memory find <text> searches; /memory edit <id> <text> rewords one".to_string());
        lines.push("  /memory session|day|stats|recall show the other layers".to_string());
        lines.push(
            "  /memory recall <text> also puts this session's summary and the recent \
             day summaries into the next request"
                .to_string(),
        );
        lines
    }

    /// `/memory session`: the summary the next prompt would inject.
    fn session_memory_report(&self) -> Vec<String> {
        let paths = self.memory_paths();
        let id = self.memory_session_id();
        let file = wind_pi_feat::memory::store::session_path(&paths, &id);
        let mut lines = vec![format!("Session memory: {id}")];
        match wind_pi_feat::memory::store::read_session(&paths, &id) {
            Some(summary) => {
                for line in
                    wind_pi_feat::memory::store::render_session_summary(&summary).lines()
                {
                    lines.push(format!("  {line}"));
                }
                lines.push(format!("  updated {} message(s) in view", summary.source_messages));
                // Keywords are the search index for L1, not prompt context:
                // shown here so a recall can be aimed at them.
                if !summary.keywords.is_empty() {
                    lines.push(format!("  keywords: {}", summary.keywords.join(", ")));
                }
            }
            None => lines.push("  no summary yet; one is written when a task finishes".to_string()),
        }
        lines.push(format!("  file: {}", file.display()));
        lines
    }

    /// `/memory day [date]`: one day's summary, defaulting to today.
    fn day_memory_report(&self, date: &str) -> Vec<String> {
        let paths = self.memory_paths();
        let date = if date.trim().is_empty() {
            super::local_day()
        } else {
            date.trim().to_string()
        };
        let daily = wind_pi_feat::memory::store::read_day(&paths, &date);
        let mut lines = vec![format!("Daily memory: {date}")];
        let empty = daily.sessions.is_empty()
            && daily.highlights.is_empty()
            && daily.decisions.is_empty()
            && daily.carried_forward.is_empty();
        if empty {
            lines.push("  nothing recorded for this day".to_string());
        } else {
            for line in wind_pi_feat::memory::store::render_day(&daily).lines() {
                lines.push(format!("  {line}"));
            }
        }
        lines.push(format!(
            "  file: {}",
            wind_pi_feat::memory::store::day_path(&paths, &date).display()
        ));
        lines
    }

    /// `/memory stats`: layer sizes against the configured budgets.
    fn memory_stats_report(&self) -> Vec<String> {
        let paths = self.memory_paths();
        let id = self.memory_session_id();
        let memory = &self.settings.memory;
        let sessions = wind_pi_feat::memory::store::read_session_index(&paths).len();
        let days = day_files(&paths).len();
        let mut lines = vec![format!("Layers ({})", paths.project.display())];
        lines.push(format!(
            "  L3 long-term  {} fact(s), {} pending, budget {} tok",
            self.memory.entries().len(),
            self.memory.pending().len(),
            memory.budget_tokens()
        ));
        lines.push(format!(
            "  L1 sessions   {sessions} summarised, this one: {}, budget {} tok",
            if wind_pi_feat::memory::store::session_path(&paths, &id).exists() {
                "present"
            } else {
                "none"
            },
            memory.session_tokens
        ));
        lines.push(format!(
            "  L2 days       {days} day file(s), inject {} recent, budget {} tok",
            memory.days_to_inject, memory.daily_tokens
        ));
        lines.push(format!(
            "  evaluator     {}, every {} turn(s)",
            memory.eval_mode, memory.eval_every_turns
        ));
        // A failed evaluation does not advance the cursor, so it retries on the
        // next boundary; showing it here is what keeps a silent failure from
        // looking like "there was nothing to remember".
        let cursor = wind_pi_feat::memory::store::read_cursor(&paths);
        let waiting = wind_pi_feat::memory::store::pending_retries(&cursor);
        if let Some(last) = waiting.last() {
            let reason: String = last.reason.chars().take(80).collect();
            lines.push(format!(
                "  retry         {} task(s) failed, newest: {reason}",
                waiting.len()
            ));
        }
        lines
    }

    /// `/memory recall <text>`: the same needle across L1, L2, and L3.
    ///
    /// The report is printed here; the caller turns the command into
    /// [`Action::RecallMemory`], which is what actually injects L1/L2 into the
    /// next request.
    fn memory_recall_report(&self, needle: &str) -> Vec<String> {
        let needle = needle.trim();
        let mut lines = vec![format!("Memory matching {needle:?}:")];
        let paths = self.memory_paths();
        for entry in self.memory.find(needle) {
            lines.push(format!("  L3  {}  {}", entry.id, entry.text));
        }
        for date in day_files(&paths).into_iter().take(30) {
            let daily = wind_pi_feat::memory::store::read_day(&paths, &date);
            let text = wind_pi_feat::memory::store::render_day(&daily);
            if wind_pi_feat::memory::store::matches_text(&text, needle) {
                lines.push(format!("  L2  {date}  (day summary)"));
            }
        }
        for id in wind_pi_feat::memory::store::read_session_index(&paths) {
            let Some(summary) = wind_pi_feat::memory::store::read_session(&paths, &id) else {
                continue;
            };
            // Keywords and key-turn notes are searchable even though they are
            // not part of the injected body.
            let text = wind_pi_feat::memory::store::session_search_text(&summary);
            if wind_pi_feat::memory::store::matches_text(&text, needle) {
                lines.push(format!("  L1  {id}  (session summary)"));
            }
        }
        if lines.len() == 1 {
            lines.push("  none".to_string());
        }
        lines
    }

    /// `/memory note <text>`: add one highlight to today's L2 file by hand.
    fn note_today(&self, text: &str) -> std::result::Result<PathBuf, String> {
        let paths = self.memory_paths();
        let date = super::local_day();
        let mut daily = wind_pi_feat::memory::store::read_day(&paths, &date);
        if !daily.highlights.iter().any(|line| line == text) {
            daily.highlights.push(text.to_string());
        }
        daily.updated = wind_pi_base::types::now_millis();
        wind_pi_feat::memory::store::write_day(&paths, &daily)
            .map_err(|error| format!("could not write the day file: {error:#}"))?;
        Ok(wind_pi_feat::memory::store::day_path(&paths, &date))
    }

    /// Rebuilds the visible transcript from restored session messages.
    pub fn restore_transcript(&mut self, messages: &[Message]) {
        self.items.clear();
        for message in messages {
            match message {
                Message::System { .. } => {}
                Message::User { content, .. } => self.items.push(Item::User(content.clone())),
                Message::Assistant(assistant) => {
                    let text = assistant.text();
                    if !text.is_empty() {
                        self.items.push(Item::Assistant { text, done: true });
                    }
                    for call in assistant.tool_calls() {
                        self.items.push(Item::Tool {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            summary: summarize_call(&call),
                            args: call.arguments.to_string(),
                            result: None,
                            detail: String::new(),
                        });
                    }
                }
                Message::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                    ..
                } => {
                    let found = self.items.iter_mut().rev().find(|item| {
                        matches!(item, Item::Tool { id, result, .. } if id == tool_call_id && result.is_none())
                    });
                    if let Some(Item::Tool { result, detail, .. }) = found {
                        *result = Some(ToolOutcome {
                            ok: !is_error,
                            elapsed: 0.0,
                            summary: if *is_error { "error" } else { "ok" }.to_string(),
                        });
                        *detail = content.clone();
                    }
                }
            }
        }
        self.mark_dirty();
    }

    pub fn push_error(&mut self, message: impl Into<String>) {
        self.items.push(Item::Error(message.into()));
        self.mark_dirty();
    }

    pub fn push_notice(&mut self, message: impl Into<String>) {
        self.items.push(Item::Notice(message.into()));
        self.mark_dirty();
    }

    /// The `/session` panel's help: this session, then every form of the
    /// command.
    fn push_session_help(&mut self) {
        let mut summary = self.session_summary();
        summary.push_str("\n  /session list      recent sessions in this directory (10)");
        summary.push_str("\n  /session resume    open the session picker (Up/Down, Enter)");
        summary.push_str("\n  /session <id>      switch to that session (a prefix is enough)");
        summary.push_str("\n  /session continue  switch to the most recent other session");
        summary.push_str("\n  /session new       start a new session");
        summary.push_str("\n  /session rename <name>  name this session");
        summary.push_str("\n  /session clone     copy this session into a new one");
        summary.push_str("\n  /session export [path]  export as JSONL or HTML");
        summary.push_str("\n  /session import <path>  import a session file");
        summary.push_str("\n  /session share     upload as a secret GitHub gist");
        summary.push_str("\n  /session instances other wind-pi processes writing here");
        summary.push_str("\n  /session summary   what the next prompt remembers about this task");
        summary.push_str("\n  /session summary edit  reword that summary in $EDITOR");
        self.push_notice(summary);
    }

    /// Prints the session's name; `/session rename` with no argument asks,
    /// because the name has no other readout.
    fn show_session_name(&mut self) {
        let message = match &self.session_name {
            Some(name) => format!("session name: {name}"),
            None => "this session has no name (use /session rename <name>)".to_string(),
        };
        self.push_notice(message);
    }

    /// Routes `/session <subcommand>` to the action it names.
    ///
    /// The session verbs exist only here: `/new`, `/name`, `/clone`, `/export`,
    /// `/import`, `/share`, `/instances` and `/resume` were removed so there is
    /// one entry point per action. `keybindings.json` ids (`cmd.new`, ...) are
    /// unaffected — they submit the `/session` form.
    fn session_command(&mut self, rest: &str) -> Action {
        let rest = rest.trim();
        if rest.is_empty() {
            self.push_session_help();
            return Action::None;
        }
        let (word, argument) = match rest.split_once(char::is_whitespace) {
            Some((word, argument)) => (word, argument.trim()),
            None => (rest, ""),
        };
        // Only a known word is a subcommand. Everything else is an id or a
        // session file, which may contain spaces, so the whole line is resolved.
        let known = matches!(
            word,
            "list"
                | "continue"
                | "resume"
                | "new"
                | "clone"
                | "share"
                | "instances"
                | "rename"
                | "name"
                | "export"
                | "import"
                | "summary"
        );
        if !known {
            return Action::SessionSwitch(rest.to_string());
        }
        match (word, argument.is_empty()) {
            ("list", true) => Action::SessionList,
            ("continue", true) => Action::SessionContinue,
            ("resume", true) => Action::Resume,
            ("new", true) => Action::NewSession,
            ("clone", true) => Action::Clone,
            ("share", true) => Action::Share,
            ("instances", true) => Action::ListInstances,
            ("rename" | "name", true) => {
                self.show_session_name();
                Action::None
            }
            ("export", true) => Action::Export(None),
            ("import", true) => {
                self.push_notice("usage: /session import <path>".to_string());
                Action::None
            }
            ("rename" | "name", false) => Action::SetName(argument.to_string()),
            ("export", false) => Action::Export(Some(argument.to_string())),
            ("import", false) => Action::Import(argument.to_string()),
            ("summary", true) => {
                // The L1 summary, not the token counters: `/session summary`
                // answers "what will the next prompt remember about this task".
                let lines = self.session_memory_report();
                self.items.push(Item::Notice(lines.join("\n")));
                self.mark_dirty();
                Action::None
            }
            ("summary", false) => match argument {
                "edit" => {
                    let paths = self.memory_paths();
                    let id = self.memory_session_id();
                    if !wind_pi_feat::memory::store::session_path(&paths, &id).exists() {
                        self.push_notice(
                            "no session summary yet; finish one task and it appears".to_string(),
                        );
                        return Action::None;
                    }
                    Action::MemoryEditFile {
                        path: wind_pi_feat::memory::store::session_path(&paths, &id),
                        json: true,
                    }
                }
                _ => {
                    self.push_notice("usage: /session summary [edit]".to_string());
                    Action::None
                }
            },
            // A bare subcommand with a stray argument (`/session new x`) is a
            // typo, not an id: say what the forms are.
            _ => {
                self.push_session_help();
                Action::None
            }
        }
    }

    fn session_summary(&self) -> String {
        let mut lines = Vec::new();
        match &self.session_path {
            Some(path) => lines.push(format!("session: {}", path.display())),
            None => lines.push("session: not persisted (--no-session)".to_string()),
        }
        if let Some(name) = &self.session_name {
            lines.push(format!("name: {name}"));
        }
        lines.push(format!(
            "usage: in {} / out {} tokens",
            self.usage.input, self.usage.output
        ));
        match self.settings.usage_cost(&self.usage) {
            Some(cost) => lines.push(format!("cost: ${:.4}", cost)),
            None => lines.push("cost: unknown (no catalog pricing for this model)".to_string()),
        }
        let messages = self
            .items
            .iter()
            .filter(|item| matches!(item, Item::User(_)))
            .count();
        lines.push(format!("user messages: {messages}"));
        lines.join("\n")
    }

    /// Opens the session picker on a list of sessions.
    pub fn open_resume_panel(&mut self, sessions: Vec<SessionSummary>) {
        if sessions.is_empty() {
            return;
        }
        self.resume = Some(ResumeState {
            sessions,
            index: 0,
            filter: String::new(),
            renaming: None,
        });
    }

    /// Replaces the picker list after a delete or rename, keeping the filter.
    pub fn refresh_resume(&mut self, sessions: Vec<SessionSummary>) {
        if sessions.is_empty() {
            self.resume = None;
            return;
        }
        if let Some(state) = &mut self.resume {
            state.sessions = sessions;
            let visible = state.filtered().len();
            state.index = state.index.min(visible.saturating_sub(1));
        } else {
            self.open_resume_panel(sessions);
        }
    }

    fn handle_resume_key(&mut self, key: KeyEvent) -> Action {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);

        // Rename mode: characters go to the new name.
        if let Some(renaming) = self
            .resume
            .as_mut()
            .and_then(|state| state.renaming.as_mut())
        {
            match key.code {
                KeyCode::Esc => {
                    if let Some(state) = &mut self.resume {
                        state.renaming = None;
                    }
                }
                KeyCode::Enter => {
                    let name = renaming.clone();
                    let path = self
                        .resume
                        .as_ref()
                        .and_then(ResumeState::current)
                        .map(|summary| summary.path.clone());
                    if let Some(state) = &mut self.resume {
                        state.renaming = None;
                    }
                    return path
                        .map(|path| Action::RenameSession { path, name })
                        .unwrap_or(Action::None);
                }
                KeyCode::Backspace => {
                    renaming.pop();
                }
                KeyCode::Char(character) if !control => renaming.push(character),
                _ => {}
            }
            return Action::None;
        }

        match key.code {
            KeyCode::Esc => {
                let has_filter = self
                    .resume
                    .as_ref()
                    .is_some_and(|state| !state.filter.is_empty());
                if has_filter {
                    if let Some(state) = &mut self.resume {
                        state.filter.clear();
                        state.index = 0;
                    }
                } else {
                    self.resume = None;
                }
                Action::None
            }
            KeyCode::Up => {
                if let Some(state) = &mut self.resume {
                    state.index = state.index.saturating_sub(1);
                }
                Action::None
            }
            KeyCode::Down => {
                let visible = self
                    .resume
                    .as_ref()
                    .map_or(0, |state| state.filtered().len());
                if let Some(state) = &mut self.resume {
                    state.index = (state.index + 1).min(visible.saturating_sub(1));
                }
                Action::None
            }
            KeyCode::Char('d') | KeyCode::Char('D') if control => {
                let path = self
                    .resume
                    .as_ref()
                    .and_then(ResumeState::current)
                    .map(|summary| summary.path.clone());
                path.map(Action::DeleteSession).unwrap_or(Action::None)
            }
            KeyCode::Char('r') | KeyCode::Char('R') if control => {
                let current = self.resume.as_ref().and_then(ResumeState::current);
                if let Some(summary) = current {
                    let name = summary.name.clone().unwrap_or_default();
                    if let Some(state) = &mut self.resume {
                        state.renaming = Some(name);
                    }
                }
                Action::None
            }
            KeyCode::Backspace => {
                if let Some(state) = &mut self.resume {
                    state.filter.pop();
                    state.index = 0;
                }
                Action::None
            }
            KeyCode::Char(character) if !control => {
                if let Some(state) = &mut self.resume {
                    state.filter.push(character);
                    state.index = 0;
                }
                Action::None
            }
            KeyCode::Enter => {
                let path = self
                    .resume
                    .as_ref()
                    .and_then(ResumeState::current)
                    .map(|summary| summary.path.clone());
                self.resume = None;
                path.map(Action::ResumeSession).unwrap_or(Action::None)
            }
            _ => Action::None,
        }
    }

    /// Opens the settings panel on a copy of the current settings.
    pub fn open_settings(&mut self) {
        self.settings_draft = SettingsDraft::from(&self.settings);
        self.settings_error = None;
        self.settings_open = true;
        // Keep the page, but never leave the cursor on a field the page hides.
        self.settings_group = self.settings_group.min(Group::ALL.len() - 1);
        let keys = SettingKey::in_group(Group::ALL[self.settings_group]);
        if !keys.iter().any(|key| key.index() == self.settings_field) {
            self.settings_field = keys.first().map(|key| key.index()).unwrap_or(0);
        }
    }

    /// Moves the cursor inside the open page.
    fn move_settings_field(&mut self, forward: bool) {
        let keys = SettingKey::in_group(Group::ALL[self.settings_group]);
        if keys.is_empty() {
            return;
        }
        let position = keys
            .iter()
            .position(|key| key.index() == self.settings_field)
            .unwrap_or(0);
        let next = if forward {
            (position + 1) % keys.len()
        } else {
            (position + keys.len() - 1) % keys.len()
        };
        self.settings_field = keys[next].index();
    }

    /// Pages through the groups, landing on the first field of each.
    fn switch_settings_group(&mut self, forward: bool) {
        let count = Group::ALL.len();
        self.settings_group = if forward {
            (self.settings_group + 1) % count
        } else {
            (self.settings_group + count - 1) % count
        };
        let keys = SettingKey::in_group(Group::ALL[self.settings_group]);
        if let Some(first) = keys.first() {
            self.settings_field = first.index();
        }
    }

    fn cancel_settings(&mut self) {
        self.settings_open = false;
        self.settings_error = None;
    }

    /// 切到一条已配置模型：模型、端点、Key、上下文整套生效并持久化。
    ///
    /// 这条没有 Key 时只提醒，不抢屏幕：循环键（Ctrl+P）也会走这里。
    fn switch_profile(&mut self, name: &str) {
        self.settings_draft = SettingsDraft::from(&self.settings);
        *self
            .settings_draft
            .field_mut(SettingKey::ModelProfile.index()) = name.to_string();
        self.save_settings();
        if self.settings_error.is_some() {
            self.settings_open = true;
            self.settings_group = 0;
            self.settings_field = SettingKey::ModelProfile.index();
            return;
        }
        match self.settings.active_profile().cloned() {
            Some(profile) if profile.has_key() => {
                self.push_notice(format!("model: {} · {}", profile.name, profile.summary()))
            }
            Some(profile) => {
                let env = profile
                    .preset
                    .as_deref()
                    .and_then(wind_pi_base::providers::find)
                    .map(|preset| format!(" or export {}", preset.api_key_env))
                    .unwrap_or_default();
                self.push_notice(format!(
                    "model: {} · {} — no API key yet; /settings row API Key{env}",
                    profile.name, profile.model
                ));
            }
            None => self.push_notice(format!("profile: {name}")),
        }
    }

    /// "从预设新建"：用目录里的一条模型建一条已配置模型并选中。
    ///
    /// `configure` 为真时直接把面板停在 API Key 一行（用户刚在列表里挑了这条，
    /// 下一步就是填 Key）；为假时只留一条提示，免得 Ctrl+P 循环时抢屏幕。
    fn add_profile_from_preset(
        &mut self,
        model: &wind_pi_base::models::ModelInfo,
        configure: bool,
    ) {
        let profile = wind_pi_base::profiles::ModelProfile::from_catalog(
            model,
            &self.settings.model_profiles,
        );
        let name = profile.name.clone();
        let mut settings = self.settings.clone();
        settings.upsert_profile(profile, true);
        self.settings_draft = SettingsDraft::from(&settings);
        self.save_settings();
        if self.settings_error.is_some() {
            return;
        }
        if !configure {
            self.push_notice(format!("model: {name} — /settings to paste its API key"));
            return;
        }
        self.open_settings();
        self.settings_group = 0;
        self.settings_field = SettingKey::ApiKey.index();
        self.settings_error = Some(format!(
            "{name}: paste the API key, Enter saves (blank keeps it unset)"
        ));
    }

    /// "自定义新建"：打开面板，把名字打在 `Profile` 一行就能保存当前这套值。
    fn start_custom_profile(&mut self) {
        self.open_settings();
        self.settings_group = 0;
        self.settings_field = SettingKey::ModelProfile.index();
        self.settings_error = Some(
            "type a name to save this model, then edit Base URL / API Key / Context tokens"
                .to_string(),
        );
    }

    /// Switches models and persists the change, keeping the panel open on error.
    ///
    /// `/model <text>` reaches here: a configured name or a model id that a
    /// profile already carries selects that profile; a known catalog model
    /// becomes a new profile (so the endpoint and key have somewhere to go);
    /// anything else edits the custom (unnamed) slot as before.
    fn switch_model(&mut self, model: &str) {
        self.switch_model_ext(model, true)
    }

    /// `configure` decides whether a newly created profile opens the panel.
    fn switch_model_ext(&mut self, model: &str, configure: bool) {
        if model.is_empty() {
            self.open_settings();
            self.settings_group = 0;
            self.settings_field = SettingKey::ModelProfile.index();
            return;
        }
        if self
            .settings
            .model_profiles
            .iter()
            .any(|profile| profile.name.eq_ignore_ascii_case(model))
        {
            self.switch_profile(model);
            return;
        }
        if let Some(profile) = self
            .settings
            .model_profiles
            .iter()
            .find(|profile| profile.model.eq_ignore_ascii_case(model))
        {
            let name = profile.name.clone();
            self.switch_profile(&name);
            return;
        }
        if let Some(info) = wind_pi_base::models::ModelCatalog::global().find(model) {
            let info = info.clone();
            self.add_profile_from_preset(&info, configure);
            return;
        }
        self.settings_draft = SettingsDraft::from(&self.settings);
        *self.settings_draft.field_mut(SettingKey::Model.index()) = model.to_string();
        self.save_settings();
        if self.settings_error.is_some() {
            self.settings_open = true;
            self.settings_group = 0;
            self.settings_field = SettingKey::Model.index();
        }
    }

    /// Recomputes the completion popup from the current input.
    /// Recomputes the completion menu after the text changed.
    pub(crate) fn refresh_completion(&mut self) {
        self.update_completion();
    }

    fn update_completion(&mut self) {
        self.completion = None;
        let text = self.input.text();

        // Command arguments: /thinking <level>, /theme <name>, /model <id>.
        if let Some((command, argument)) = split_command_argument(&text) {
            let candidates = self.argument_candidates(command);
            if !candidates.is_empty() {
                let items: Vec<String> = candidates
                    .into_iter()
                    .filter(|candidate| candidate.starts_with(argument))
                    .collect();
                if !items.is_empty() {
                    self.completion = Some(Completion {
                        items,
                        index: 0,
                        kind: CompletionKind::Argument,
                        command: Some(command.to_string()),
                    });
                }
                return;
            }
        }

        let token = text.split_whitespace().last().unwrap_or_default();
        if token.starts_with('/') && !token[1..].contains('/') {
            let items: Vec<String> = self
                .command_candidates()
                .into_iter()
                .filter(|command| command.starts_with(token))
                .collect();
            if items.iter().any(|item| item != token) {
                self.completion = Some(Completion {
                    items,
                    index: 0,
                    kind: CompletionKind::Command,
                    command: None,
                });
            }
        } else if let Some(reference) = token.strip_prefix('@') {
            let (directory, prefix) = match reference.rsplit_once('/') {
                Some((dir, prefix)) => (format!("{dir}/"), prefix.to_string()),
                None => (String::new(), reference.to_string()),
            };
            let dir_path = if directory.is_empty() {
                self.cwd.clone()
            } else {
                self.cwd.join(&directory)
            };
            let Ok(entries) = std::fs::read_dir(&dir_path) else {
                return;
            };
            let mut items: Vec<String> = entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !name.starts_with(&prefix) {
                        return None;
                    }
                    let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
                    Some(format!(
                        "{directory}{name}{}",
                        if is_dir { "/" } else { "" }
                    ))
                })
                .collect();
            items.sort();
            if !items.is_empty() {
                self.completion = Some(Completion {
                    items,
                    index: 0,
                    kind: CompletionKind::File,
                    command: None,
                });
            }
        }
    }

    fn argument_candidates(&self, command: &str) -> Vec<String> {
        match command {
            "/thinking" => THINKING_LEVELS
                .iter()
                .map(|level| level.to_string())
                .collect(),
            "/session" => [
                "list",
                "resume",
                "continue",
                "new",
                "rename",
                "clone",
                "export",
                "import",
                "share",
                "instances",
                "summary",
            ]
            .iter()
            .map(|word| word.to_string())
            .collect(),
            "/memory" => [
                "long",
                "session",
                "day",
                "stats",
                "recall",
                "note",
                "eval-now",
                "pending",
                "on",
                "off",
                "find",
                "edit",
                "accept",
                "reject",
                "forget",
            ]
            .iter()
            .map(|word| word.to_string())
            .collect(),
            "/goal" => vec!["on".to_string(), "off".to_string(), "status".to_string()],
            "/theme" => Theme::names().iter().map(|name| name.to_string()).collect(),
            "/model" => {
                // 已配置模型优先：`/model <name>` 才是日常要打的那个。
                let mut candidates = self.settings.profile_names();
                candidates.extend(
                    wind_pi_base::models::ModelCatalog::global()
                        .models()
                        .iter()
                        .map(|model| model.id.clone()),
                );
                candidates
            }
            _ => Vec::new(),
        }
    }

    /// Applies the selected completion to the input.
    fn apply_completion(&mut self) {
        let Some(completion) = self.completion.take() else {
            return;
        };
        let Some(item) = completion.items.get(completion.index) else {
            return;
        };
        let text = self.input.text();
        let new_text = match completion.kind {
            CompletionKind::Command => {
                let start = text.rfind(char::is_whitespace).map_or(0, |index| index + 1);
                let mut value = text[..start].to_string();
                value.push_str(item);
                if command_takes_argument(item) {
                    value.push(' ');
                }
                value
            }
            CompletionKind::Argument => {
                let command = completion.command.as_deref().unwrap_or("");
                format!("{command} {item}")
            }
            CompletionKind::File => {
                let start = text.rfind(char::is_whitespace).map_or(0, |index| index + 1);
                format!("{}@{item}", &text[..start])
            }
        };
        self.input.set_text(&new_text);
        self.mark_dirty();
    }

    /// Applies settings loaded from disk without restarting the session.
    pub fn apply_settings(&mut self, settings: Settings) {
        self.theme = Theme::from_settings(&settings);
        self.settings = settings;
        self.settings_draft = SettingsDraft::from(&self.settings);
        self.mark_dirty();
        self.push_notice("reloaded settings");
    }

    /// Sets the TUI theme and persists it.
    fn switch_theme(&mut self, name: &str) {
        let theme = match Theme::resolve(name) {
            Ok(theme) => theme,
            Err(error) => {
                self.push_error(error);
                return;
            }
        };
        self.theme = theme;
        self.settings.theme = if name.eq_ignore_ascii_case("dark") {
            None
        } else {
            Some(name.to_string())
        };
        self.settings_draft = SettingsDraft::from(&self.settings);
        self.save_settings();
        self.mark_dirty();
        self.push_notice(format!("theme: {name}"));
    }

    /// Cycles through the configured models, falling back to the catalog when
    /// nothing is configured yet, and persists the choice.
    fn cycle_model(&mut self, forward: bool) {
        let names = self.settings.profile_names();
        if !names.is_empty() {
            let current = names.iter().position(|name| {
                self.settings
                    .model_profile
                    .as_deref()
                    .is_some_and(|active| active.eq_ignore_ascii_case(name))
            });
            let index = match (current, forward) {
                (Some(index), true) => (index + 1) % names.len(),
                (Some(index), false) => (index + names.len() - 1) % names.len(),
                (None, true) => 0,
                (None, false) => names.len() - 1,
            };
            let name = names[index].clone();
            self.switch_profile(&name);
            return;
        }
        let models: Vec<String> = wind_pi_base::models::ModelCatalog::global()
            .models()
            .iter()
            .filter(|model| self.model_in_scope(&model.id, &model.provider))
            .map(|model| model.id.clone())
            .collect();
        if models.is_empty() {
            return;
        }
        let current = models
            .iter()
            .position(|model| model.eq_ignore_ascii_case(&self.settings.model));
        let index = match (current, forward) {
            (Some(index), true) => (index + 1) % models.len(),
            (Some(index), false) => (index + models.len() - 1) % models.len(),
            (None, true) => 0,
            (None, false) => models.len() - 1,
        };
        let model = models[index].clone();
        self.switch_model_ext(&model, false);
        self.push_notice(format!("model: {model}"));
    }

    fn model_in_scope(&self, id: &str, provider: &str) -> bool {
        let Some(patterns) = &self.settings.scoped_models else {
            return true;
        };
        patterns.iter().any(|pattern| {
            let pattern = pattern.trim();
            if pattern.is_empty() {
                return false;
            }
            pattern.eq_ignore_ascii_case(id)
                || pattern.eq_ignore_ascii_case(&format!("{provider}/{id}"))
                || id
                    .to_ascii_lowercase()
                    .contains(&pattern.to_ascii_lowercase())
                || provider.eq_ignore_ascii_case(pattern)
        })
    }

    /// Cycles through thinking levels and persists the choice.
    fn cycle_thinking(&mut self) {
        let current = self.settings.thinking.as_deref().unwrap_or("off");
        let index = THINKING_LEVELS
            .iter()
            .position(|level| *level == current)
            .unwrap_or(0);
        let next = THINKING_LEVELS[(index + 1) % THINKING_LEVELS.len()];
        self.switch_thinking(next);
        self.push_notice(format!("thinking: {next}"));
    }

    /// Sets the thinking level and persists it.
    fn switch_thinking(&mut self, level: &str) {
        const LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
        if !LEVELS.contains(&level) {
            self.push_error(format!("unknown thinking level: {level}"));
            return;
        }
        self.settings.thinking = if level == "off" {
            None
        } else {
            Some(level.to_string())
        };
        self.settings_draft = SettingsDraft::from(&self.settings);
        self.save_settings();
        if self.settings_error.is_some() {
            self.settings_open = true;
            self.settings_field = 7;
        }
    }

    /// One line describing the current goal-mode state, for `/goal status`.
    fn goal_status_line(&self) -> String {
        let on = self.settings.goal_enabled.unwrap_or(false);
        let planner = self.settings.planner.as_deref().unwrap_or("static");
        let analyze = self.settings.planner_analyze.unwrap_or(false);
        if on {
            format!("goal mode: on (planner: {planner}, analysis: {analyze})")
        } else {
            format!("goal mode: off (use /goal on to enable; planner: {planner})")
        }
    }

    /// Turns goal mode on or off and reports the resulting state.
    ///
    /// Goal mode needs a recursive planner and an analysis pass (the analysis
    /// is what produces the definition of done). Enabling it turns both on, so
    /// `/goal` alone is enough; turning it off leaves the other two as they are.
    fn set_goal_mode(&mut self, enabled: bool) {
        if enabled {
            if self.settings.planner.as_deref() != Some("recursive") {
                self.settings.planner = Some("recursive".to_string());
            }
            self.settings.planner_analyze = Some(true);
        }
        self.settings.goal_enabled = Some(enabled);
        let saved = self
            .settings
            .save_to(&self.settings_path)
            .map(|()| format!("saved to {}", self.settings_path.display()))
            .unwrap_or_else(|error| format!("not saved: {error:#}"));
        let state = if enabled {
            "on (recursive planner + analysis)"
        } else {
            "off"
        };
        self.items
            .push(Item::Notice(format!("goal mode {state}; {saved}")));
        self.mark_dirty();
    }

    /// Validates the draft, writes the config file, and applies it to new runs.
    fn save_settings(&mut self) {
        let settings = match self.settings_draft.to_settings() {
            Ok(settings) => settings,
            Err(error) => {
                self.settings_error = Some(format!("{error:#}"));
                return;
            }
        };
        match settings.save_to(&self.settings_path) {
            Ok(()) => {
                self.theme = Theme::from_settings(&settings);
                self.settings = settings;
                self.settings_open = false;
                self.settings_error = None;
                self.items.push(Item::Notice(format!(
                    "settings saved to {}",
                    self.settings_path.display()
                )));
                self.mark_dirty();
            }
            Err(error) => {
                self.settings_error = Some(format!(
                    "{error:#}. Set WIND_PI_HOME to a writable directory."
                ));
            }
        }
    }

    fn handle_settings_key(&mut self, key: KeyEvent) -> Action {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.cancel_settings(),
            KeyCode::Char('c') | KeyCode::Char('C') if control => self.cancel_settings(),
            KeyCode::Enter => self.save_settings(),
            KeyCode::Char('s') | KeyCode::Char('S') if control => self.save_settings(),
            KeyCode::Tab => self.switch_settings_group(true),
            KeyCode::BackTab => self.switch_settings_group(false),
            KeyCode::Down => self.move_settings_field(true),
            KeyCode::Up => self.move_settings_field(false),
            KeyCode::Backspace => {
                self.settings_draft.field_mut(self.settings_field).pop();
            }
            KeyCode::Char(character) if !control => {
                self.settings_draft
                    .field_mut(self.settings_field)
                    .push(character);
            }
            _ => {}
        }
        Action::None
    }

    /// Queues the editor text for the running turn: Enter steers the next
    /// request, Alt+Enter continues after the run would have settled.
    fn enqueue_message(&mut self, follow_up: bool) {
        let text = self.input.take();
        if text.trim().is_empty() {
            return;
        }
        let expanded = wind_pi_base::input::expand(&self.cwd, &text);
        let message = Message::User {
            content: expanded.text,
            images: expanded.images,
            timestamp: now_millis(),
        };
        let kind = if follow_up {
            self.queue.follow_up(message);
            "follow-up"
        } else {
            self.queue.steer(message);
            "steering"
        };
        self.items
            .push(Item::Notice(format!("{kind} queued: {text}")));
        // Queuing is the only thing Enter does mid-run, so it must be visible.
        // While scrolled up it was not: the box emptied, the transcript did not
        // move, and the prompt looked broken until the program was closed.
        self.follow = true;
        self.mark_dirty();
    }

    /// Moves the most recently queued message back into the editor.
    fn take_back_queued(&mut self) {
        if let Some(Message::User { content, .. }) = self.queue.take_back() {
            self.input.insert_str(&content);
            self.mark_dirty();
        }
    }

    /// Opens the session tree panel with a snapshot of the current entries.
    pub fn open_tree(&mut self, rows: Vec<wind_pi_base::session::TreeRow>) {
        self.tree = Some(TreeState {
            rows,
            index: 0,
            filter: String::new(),
        });
        self.mark_dirty();
    }

    /// Keys while the tree is open: type to filter, arrows to move, Enter to
    /// check out the highlighted entry, Esc to close.
    fn handle_tree_key(&mut self, key: KeyEvent) -> Action {
        let mut checkout = None;
        let mut close = false;
        if let Some(tree) = self.tree.as_mut() {
            match key.code {
                KeyCode::Esc => close = true,
                KeyCode::Up => tree.index = tree.index.saturating_sub(1),
                KeyCode::Down => {
                    let last = tree.filtered().len().saturating_sub(1);
                    tree.index = (tree.index + 1).min(last);
                }
                KeyCode::PageUp => tree.index = tree.index.saturating_sub(10),
                KeyCode::PageDown => {
                    let last = tree.filtered().len().saturating_sub(1);
                    tree.index = (tree.index + 10).min(last);
                }
                KeyCode::Backspace => {
                    tree.filter.pop();
                    tree.index = 0;
                }
                KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    tree.filter.push(character);
                    tree.index = 0;
                }
                KeyCode::Enter => {
                    checkout = tree.current().map(|row| row.id.clone());
                    close = true;
                }
                _ => {}
            }
        }
        if close {
            self.tree = None;
        }
        self.mark_dirty();
        match checkout {
            Some(id) => Action::Checkout(id),
            None => Action::None,
        }
    }

    /// Keys while the model picker is open: type to filter, arrows to move,
    /// Enter to pick, Esc to close (Esc also steps back from the preset list).
    fn handle_model_picker_key(&mut self, key: KeyEvent) -> Action {
        enum Outcome {
            Keep,
            Close,
            Item(PickItem),
            Preset(&'static wind_pi_base::models::ModelInfo),
            Delete(String),
        }
        let outcome = {
            let settings = &self.settings;
            let Some(picker) = self.model_picker.as_mut() else {
                return Action::None;
            };
            match key.code {
                KeyCode::Esc => {
                    if picker.mode == PickMode::Presets && !settings.model_profiles.is_empty() {
                        picker.mode = PickMode::Profiles;
                        picker.filter.clear();
                        picker.index = 0;
                        Outcome::Keep
                    } else {
                        Outcome::Close
                    }
                }
                KeyCode::Up => {
                    picker.index = picker.index.saturating_sub(1);
                    Outcome::Keep
                }
                KeyCode::Down => {
                    let last = picker.len(settings).saturating_sub(1);
                    picker.index = (picker.index + 1).min(last);
                    Outcome::Keep
                }
                KeyCode::PageUp => {
                    picker.index = picker.index.saturating_sub(10);
                    Outcome::Keep
                }
                KeyCode::PageDown => {
                    let last = picker.len(settings).saturating_sub(1);
                    picker.index = (picker.index + 10).min(last);
                    Outcome::Keep
                }
                KeyCode::Backspace => {
                    picker.filter.pop();
                    picker.index = 0;
                    Outcome::Keep
                }
                KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    picker.filter.push(character);
                    picker.index = 0;
                    Outcome::Keep
                }
                //  而不是 Ctrl+D：后者是全局的退出键。
                KeyCode::Delete if picker.mode == PickMode::Profiles => {
                    match picker.current_item(settings) {
                        Some(PickItem::Profile(name)) => Outcome::Delete(name),
                        _ => Outcome::Keep,
                    }
                }
                KeyCode::Enter => match picker.mode {
                    PickMode::Profiles => picker
                        .current_item(settings)
                        .map_or(Outcome::Close, Outcome::Item),
                    PickMode::Presets => picker
                        .current_model()
                        .map_or(Outcome::Close, Outcome::Preset),
                },
                _ => Outcome::Keep,
            }
        };
        match outcome {
            Outcome::Keep => {}
            Outcome::Close => self.model_picker = None,
            Outcome::Item(PickItem::Profile(name)) => {
                self.model_picker = None;
                self.switch_profile(&name);
            }
            Outcome::Item(PickItem::NewFromPreset) => {
                if let Some(picker) = self.model_picker.as_mut() {
                    picker.mode = PickMode::Presets;
                    picker.filter.clear();
                    picker.index = 0;
                }
            }
            Outcome::Item(PickItem::NewCustom) => {
                self.model_picker = None;
                self.start_custom_profile();
            }
            Outcome::Preset(model) => {
                self.model_picker = None;
                self.add_profile_from_preset(model, true);
            }
            Outcome::Delete(name) => {
                let mut settings = self.settings.clone();
                if settings.remove_profile(&name) {
                    self.settings_draft = SettingsDraft::from(&settings);
                    self.save_settings();
                    self.push_notice(format!("removed model {name}"));
                }
                let last = self
                    .model_picker
                    .as_ref()
                    .map_or(1, |picker| picker.len(&self.settings))
                    .saturating_sub(1);
                if let Some(picker) = self.model_picker.as_mut() {
                    picker.index = picker.index.min(last);
                }
            }
        }
        self.mark_dirty();
        Action::None
    }

    /// Resolves a pending question; `None` means dismissed.
    pub fn answer_question(&mut self, answer: Option<String>) {
        if let Some(pending) = self.question.take() {
            let _ = pending.request.responder.send(answer);
        }
        self.mark_dirty();
    }

    /// One key while a question modal is open: digits pick a listed option,
    /// Enter submits the typed answer, Esc dismisses.
    fn handle_question_key(&mut self, key: KeyEvent) -> Action {
        enum Outcome {
            Keep,
            Answer(Option<String>),
        }
        let outcome = {
            let Some(pending) = self.question.as_mut() else {
                return Action::None;
            };
            match key.code {
                KeyCode::Esc => Outcome::Answer(None),
                KeyCode::Enter => {
                    let answer = pending.input.trim().to_string();
                    if answer.is_empty() {
                        Outcome::Keep
                    } else {
                        Outcome::Answer(Some(answer))
                    }
                }
                KeyCode::Backspace => {
                    pending.input.pop();
                    Outcome::Keep
                }
                KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let picked = if pending.input.is_empty() {
                        character
                            .to_digit(10)
                            .and_then(|digit| digit.checked_sub(1))
                            .and_then(|index| pending.request.options.get(index as usize))
                            .cloned()
                    } else {
                        None
                    };
                    match picked {
                        Some(option) => Outcome::Answer(Some(option)),
                        None => {
                            pending.input.push(character);
                            Outcome::Keep
                        }
                    }
                }
                _ => Outcome::Keep,
            }
        };
        match outcome {
            Outcome::Keep => self.mark_dirty(),
            Outcome::Answer(answer) => self.answer_question(answer),
        }
        Action::None
    }

    /// Answers every pending approval as a denial, oldest first.
    ///
    /// Called when the turn ends or is aborted: a tool still waiting on the
    /// user must not keep the run alive after the transcript moved on.
    pub fn deny_pending_approvals(&mut self) {
        self.ceiling_confirm = false;
        while let Some(approval) = self.approvals.pop_front() {
            let _ = approval.responder.send(ApprovalDecision::Deny);
        }
    }

    /// Cancels the running turn.
    pub fn abort(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        self.response_started = None;
        self.deny_pending_approvals();
        self.answer_question(None);
        let queued = self.queue.drain_all();
        if !queued.is_empty() {
            let text = queued
                .into_iter()
                .filter_map(|message| match message {
                    Message::User { content, .. } => Some(content),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(
                    "
",
                );
            self.input.insert_str(&text);
        }
    }

    pub fn scroll_up(&mut self, lines: u16) {
        self.follow = false;
        self.scroll = self.scroll.saturating_sub(lines);
    }

    pub fn scroll_down(&mut self, lines: u16) {
        self.scroll = self.scroll.saturating_add(lines);
    }

    pub fn scroll_to_top(&mut self) {
        self.follow = false;
        self.scroll = 0;
    }

    /// Jumps to the newest line and resumes following new output.
    pub fn scroll_to_bottom(&mut self) {
        self.follow = true;
    }

    fn last_assistant_text(&self) -> Option<String> {
        self.items.iter().rev().find_map(|item| match item {
            Item::Assistant { text, .. } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        })
    }

    /// Approximate prompt-context usage in percent.
    pub fn context_percent(&self) -> Option<f64> {
        let budget = self.settings.context_budget();
        if budget == 0 {
            return None;
        }
        Some((self.usage.input as f64 / budget as f64 * 100.0).clamp(0.0, 999.0))
    }

    /// Cached transcript lines; rebuilt only when the transcript changed.
    pub fn lines(&mut self) -> &[Line<'static>] {
        if self.dirty {
            self.cached_lines = self.build_lines();
            self.dirty = false;
        }
        &self.cached_lines
    }

    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
        self.count_cache = None;
        self.needs_paint = true;
    }

    /// Takes the pending repaint request, if any.
    ///
    /// The event loop calls this instead of drawing once per event: a model
    /// that streams a thousand deltas a second then costs one frame per tick,
    /// not a thousand full transcript re-layouts.
    pub(crate) fn take_paint(&mut self) -> bool {
        std::mem::take(&mut self.needs_paint)
    }

    /// Whole seconds since the running turn started.
    ///
    /// The elapsed readout is the only thing on screen that changes without an
    /// event, so it decides how often the loop repaints while a turn is in
    /// flight. It is rounded here rather than in the renderer for that reason:
    /// a tenth-of-a-second label would force ten repaints a second, and each
    /// repaint re-lays out the whole transcript and moves the terminal cursor.
    pub fn elapsed_seconds(&self) -> u64 {
        self.run_started
            .map_or(0, |started| started.elapsed().as_secs())
    }

    /// Whether a panel owns the keyboard right now.
    ///
    /// `handle_key` routes every keystroke to the frontmost panel while one is
    /// open, so the prompt box takes no input; the renderer says so instead of
    /// leaving a prompt that looks alive and drops what is typed into it.
    pub fn panel_open(&self) -> bool {
        self.settings_open
            || self.resume.is_some()
            || self.model_picker.is_some()
            || self.tree.is_some()
            || !self.approvals.is_empty()
            || self.question.is_some()
    }

    /// Wrapped line count of the transcript at `width`.
    ///
    /// The renderer needs it every frame for the overflow test and the
    /// scrollbar geometry, and measuring wraps the whole transcript. Caching by
    /// width keeps a long session from re-wrapping everything per frame.
    pub(crate) fn transcript_line_count(&mut self, width: u16) -> usize {
        let width = width.max(1);
        if let Some((cached_width, count)) = self.count_cache
            && cached_width == width
        {
            return count;
        }
        if self.dirty {
            self.cached_lines = self.build_lines();
            self.dirty = false;
        }
        let count = Paragraph::new(Text::from(self.cached_lines.clone()))
            .wrap(Wrap { trim: false })
            .line_count(width);
        self.count_cache = Some((width, count));
        count
    }

    /// Transcript lines with styling, separated by blank lines.
    fn build_lines(&self) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if self.items.is_empty() {
            lines.push(Line::styled(
                "Ask a question, or describe a change to make in this project.",
                Style::new().fg(self.theme.dim),
            ));
        }
        for item in &self.items {
            match item {
                Item::User(text) => lines.push(Line::from(vec![
                    Span::styled(
                        "> ",
                        Style::new()
                            .fg(self.theme.user)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(text.clone(), Style::new().fg(self.theme.text)),
                ])),
                Item::Assistant { text, .. } => {
                    if !text.is_empty() {
                        lines.extend(markdown::render(text, &self.theme));
                    }
                }
                Item::Tool {
                    id: _,
                    name,
                    summary,
                    args,
                    result,
                    detail,
                } => {
                    lines.push(Line::styled(
                        format!("→ {summary}"),
                        Style::new().fg(self.theme.tool),
                    ));
                    if self.expand_tools && !args.trim().is_empty() && args != "{}" {
                        lines.push(Line::styled(
                            format!("  args: {}", truncate_text(args, 300)),
                            Style::new().fg(self.theme.dim),
                        ));
                    }
                    if let Some(outcome) = result {
                        let style = if outcome.ok {
                            Style::new().fg(self.theme.dim)
                        } else {
                            Style::new().fg(self.theme.error)
                        };
                        lines.push(Line::styled(
                            format!("← {name} ({}, {:.1}s)", outcome.summary, outcome.elapsed),
                            style,
                        ));
                    }
                    if !detail.is_empty() {
                        let detail_lines: Vec<&str> = detail.lines().collect();
                        let limit = if self.expand_tools {
                            detail_lines.len()
                        } else {
                            8
                        };
                        for line in detail_lines.iter().take(limit) {
                            lines.push(Line::styled(
                                format!("  {line}"),
                                markdown::detail_line_style(line, &self.theme),
                            ));
                        }
                        if detail_lines.len() > limit {
                            lines.push(Line::styled(
                                format!("  … {} more lines (Ctrl+O)", detail_lines.len() - limit),
                                Style::new().fg(self.theme.dim),
                            ));
                        }
                    }
                }
                Item::Notice(text) => {
                    for line in text.lines() {
                        lines.push(Line::styled(
                            line.to_string(),
                            Style::new().fg(self.theme.dim),
                        ));
                    }
                }
                Item::Error(text) => {
                    for line in text.lines() {
                        lines.push(Line::styled(
                            format!("! {line}"),
                            Style::new().fg(self.theme.error),
                        ));
                    }
                }
            }
            lines.push(Line::default());
        }
        lines
    }

    fn push_text(&mut self, delta: &str) {
        if self.response_started.is_none() {
            self.response_started = Some(Instant::now());
        }
        if let Some(Item::Assistant { text, done }) = self.items.last_mut()
            && !*done
        {
            text.push_str(delta);
            self.mark_dirty();
            return;
        }
        self.items.push(Item::Assistant {
            text: delta.to_string(),
            done: false,
        });
        self.mark_dirty();
    }

    fn finish_assistant(&mut self) {
        if let Some(Item::Assistant { done, .. }) = self.items.last_mut() {
            *done = true;
        }
        self.mark_dirty();
    }

    fn finish_tool(&mut self, id: &str, outcome: ToolOutcome, detail: String) {
        for item in self.items.iter_mut().rev() {
            if let Item::Tool {
                id: tool_id,
                result,
                detail: stored_detail,
                ..
            } = item
                && tool_id == id
                && result.is_none()
            {
                *result = Some(outcome);
                *stored_detail = detail;
                self.mark_dirty();
                return;
            }
        }
    }
}

/// Day files under `days/`, newest first. Names are the dates themselves, so a
/// reverse lexical sort is a reverse chronological one.
fn day_files(paths: &wind_pi_feat::memory::MemoryPaths) -> Vec<String> {
    let dir = wind_pi_feat::memory::store::days_dir(paths);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dates: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                return None;
            }
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_string)
        })
        .collect();
    dates.sort_unstable();
    dates.reverse();
    dates
}

fn copy_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(windows)]
    let candidates: &[(&str, &[&str])] = &[("clip", &[])];
    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates: &[(&str, &[&str])] =
        &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])];
    for (program, args) in candidates {
        if let Ok(mut child) = Command::new(program)
            .args(*args)
            .stdin(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take()
                && let Err(error) = stdin.write_all(text.as_bytes())
            {
                return Err(format!("could not write to {program}: {error}"));
            }
            return match child.wait() {
                Ok(status) if status.success() => Ok(()),
                Ok(status) => Err(format!("{program} exited with {status}")),
                Err(error) => Err(format!("{program} failed: {error}")),
            };
        }
    }
    // Last resort: OSC 52. Supported by Windows Terminal, iTerm2, kitty,
    // WezTerm, and several other terminals.
    {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        print!("]52;c;{encoded}");
        let _ = std::io::stdout().flush();
        return Ok(());
    }
    #[allow(unreachable_code)]
    Err("could not copy to clipboard".to_string())
}

fn truncate_text(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

fn split_command_argument(text: &str) -> Option<(&str, &str)> {
    if !text.starts_with('/') {
        return None;
    }
    let (command, rest) = text.split_once(char::is_whitespace)?;
    Some((command, rest.trim_start()))
}

fn command_takes_argument(command: &str) -> bool {
    matches!(
        command,
        "/thinking"
            | "/theme"
            | "/model"
            | "/tree"
            | "/session"
            | "/memory"
            | "/tree-summary"
    )
}

/// Top-level commands retired in favour of their `/session` form.
///
/// They are no longer commands, but typing one must not become a prompt: an
/// unrecognised `/word` with an argument used to fall through to the model.
const MOVED_TO_SESSION: &[&str] = &[
    "new",
    "name",
    "clone",
    "export",
    "import",
    "share",
    "instances",
    "resume",
];

/// Points a retired top-level command at its `/session` form.
fn moved_to_session(text: &str) -> Option<String> {
    let rest = text.strip_prefix('/')?;
    let word = rest.split_whitespace().next()?;
    MOVED_TO_SESSION
        .contains(&word)
        .then(|| format!("/{word} is under the session panel now: /session {rest}"))
}

/// A multi-line editor with a line/column cursor.
#[derive(Debug)]
pub struct Input {
    lines: Vec<String>,
    line: usize,
    column: usize,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            lines: vec![String::new()],
            line: 0,
            column: 0,
        }
    }
}

impl Input {
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, index: usize) -> &str {
        self.lines.get(index).map_or("", String::as_str)
    }

    /// Zero-based (line, character column).
    pub fn cursor(&self) -> (usize, usize) {
        (self.line, self.column)
    }

    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn take(&mut self) -> String {
        let text = self.text();
        self.clear();
        text
    }

    pub fn set_text(&mut self, text: &str) {
        self.clear();
        self.insert_str(text);
    }

    pub fn insert_char(&mut self, character: char) {
        let index = self.byte_column();
        self.lines[self.line].insert(index, character);
        self.column += 1;
    }

    /// Inserts text, keeping embedded newlines as line breaks.
    pub fn insert_str(&mut self, text: &str) {
        for (index, part) in text.split('\n').enumerate() {
            if index > 0 {
                self.insert_newline();
            }
            if !part.is_empty() {
                let at = self.byte_column();
                self.lines[self.line].insert_str(at, part);
                self.column += part.chars().count();
            }
        }
    }

    pub fn insert_newline(&mut self) {
        let index = self.byte_column();
        let tail = self.lines[self.line].split_off(index);
        self.lines.insert(self.line + 1, tail);
        self.line += 1;
        self.column = 0;
    }

    pub fn backspace(&mut self) -> bool {
        if self.column == 0 {
            if self.line == 0 {
                return false;
            }
            let current = self.lines.remove(self.line);
            self.line -= 1;
            self.column = self.lines[self.line].chars().count();
            self.lines[self.line].push_str(&current);
            return true;
        }
        let index = self.byte_column();
        let previous = self.lines[self.line][..index]
            .chars()
            .last()
            .map_or(0, char::len_utf8);
        self.lines[self.line].replace_range(index - previous..index, "");
        self.column -= 1;
        true
    }

    pub fn delete(&mut self) -> bool {
        let index = self.byte_column();
        if index < self.lines[self.line].len() {
            let next = self.lines[self.line][index..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
            self.lines[self.line].replace_range(index..index + next, "");
            return true;
        }
        if self.line + 1 < self.lines.len() {
            let next = self.lines.remove(self.line + 1);
            self.lines[self.line].push_str(&next);
            return true;
        }
        false
    }

    pub fn move_left(&mut self) {
        if self.column > 0 {
            self.column -= 1;
        } else if self.line > 0 {
            self.line -= 1;
            self.column = self.lines[self.line].chars().count();
        }
    }

    pub fn move_right(&mut self) {
        let length = self.lines[self.line].chars().count();
        if self.column < length {
            self.column += 1;
        } else if self.line + 1 < self.lines.len() {
            self.line += 1;
            self.column = 0;
        }
    }

    pub fn move_up(&mut self) {
        if self.line > 0 {
            self.line -= 1;
            self.column = self.column.min(self.lines[self.line].chars().count());
        }
    }

    pub fn move_down(&mut self) {
        if self.line + 1 < self.lines.len() {
            self.line += 1;
            self.column = self.column.min(self.lines[self.line].chars().count());
        }
    }

    pub fn home(&mut self) {
        self.column = 0;
    }

    pub fn end(&mut self) {
        self.column = self.lines[self.line].chars().count();
    }

    fn byte_column(&self) -> usize {
        self.lines[self.line]
            .char_indices()
            .nth(self.column)
            .map_or(self.lines[self.line].len(), |(index, _)| index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_app() -> App {
        App::new(
            Settings {
                api_key: "test-key".to_string(),
                ..Settings::default()
            },
            PathBuf::from("/work"),
            PathBuf::from("/work/config.json"),
        )
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn goal_command_toggles_and_implies_planner_settings() {
        let mut app = new_app();
        assert_eq!(app.settings.goal_enabled, None);
        app.submit("/goal on".to_string());
        assert_eq!(app.settings.goal_enabled, Some(true));
        // Enabling goal must also enable what it depends on.
        assert_eq!(app.settings.planner.as_deref(), Some("recursive"));
        assert_eq!(app.settings.planner_analyze, Some(true));
        app.submit("/goal off".to_string());
        assert_eq!(app.settings.goal_enabled, Some(false));
        // Turning goal off leaves the planner settings alone.
        assert_eq!(app.settings.planner.as_deref(), Some("recursive"));
    }

    #[test]
    fn bare_goal_command_toggles() {
        let mut app = new_app();
        app.submit("/goal".to_string());
        assert_eq!(app.settings.goal_enabled, Some(true));
        app.submit("/goal".to_string());
        assert_eq!(app.settings.goal_enabled, Some(false));
    }

    #[test]
    fn edits_text_at_the_cursor() {
        let mut input = Input::default();
        input.insert_str("abc");
        input.move_left();
        input.move_left();
        input.insert_char('X');
        assert_eq!(input.text(), "aXbc");
        assert_eq!(input.cursor(), (0, 2));
        input.backspace();
        assert_eq!(input.text(), "abc");
        input.delete();
        assert_eq!(input.text(), "ac");
    }

    #[test]
    fn handles_unicode_input() {
        let mut input = Input::default();
        input.insert_str("你好");
        assert_eq!(input.cursor(), (0, 2));
        input.backspace();
        assert_eq!(input.text(), "你");
        input.insert_char('好');
        assert_eq!(input.text(), "你好");
    }

    #[test]
    fn enter_submits_a_prompt() {
        let mut app = new_app();
        app.handle_key(key(KeyCode::Char('h')));
        app.handle_key(key(KeyCode::Char('i')));
        let action = app.handle_key(key(KeyCode::Enter));
        assert!(matches!(action, Action::Submit { text, .. } if text == "hi"));
        assert!(app.running);
        assert_eq!(app.items.len(), 1);
    }

    #[test]
    fn slash_commands_do_not_start_a_run() {
        let mut app = new_app();
        app.handle_key(key(KeyCode::Char('/')));
        for character in "clear".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        let action = app.handle_key(key(KeyCode::Enter));
        assert_eq!(action, Action::None);
        assert!(!app.running);
        assert!(app.items.is_empty());
    }

    #[test]
    fn escape_aborts_only_while_running() {
        let mut app = new_app();
        assert_eq!(app.handle_key(key(KeyCode::Esc)), Action::None);
        app.running = true;
        assert_eq!(app.handle_key(key(KeyCode::Esc)), Action::Abort);
    }

    #[test]
    fn streams_text_into_one_assistant_item() {
        let mut app = new_app();
        app.handle_ui_event(UiEvent::TextDelta("hel".to_string()));
        app.handle_ui_event(UiEvent::TextDelta("lo".to_string()));
        let Item::Assistant { text, done } = &app.items[0] else {
            panic!("expected an assistant item");
        };
        assert_eq!(text, "hello");
        assert!(!done);
        app.handle_ui_event(UiEvent::AssistantMessage {
            usage: Usage {
                input: 3,
                output: 2,
                cache_read: 0,
                cache_write: 0,
            },
            has_tool_calls: false,
        });
        let Item::Assistant { done, .. } = &app.items[0] else {
            panic!("expected an assistant item");
        };
        assert!(done);
    }

    #[test]
    fn pairs_tool_start_and_end() {
        let mut app = new_app();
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
        let Item::Tool { result, .. } = &app.items[0] else {
            panic!("expected a tool item");
        };
        let outcome = result.as_ref().unwrap();
        assert!(outcome.ok);
        assert_eq!(outcome.summary, "ok, 3 bytes");
    }

    #[test]
    fn prompt_done_clears_running_state() {
        let mut app = new_app();
        app.running = true;
        app.run_started = Some(Instant::now());
        app.handle_ui_event(UiEvent::PromptDone(Ok(())));
        assert!(!app.running);
        assert!(app.run_started.is_none());
    }

    #[test]
    fn settings_panel_pages_between_groups() {
        let mut app = new_app();
        app.open_settings();
        assert_eq!(Group::ALL[app.settings_group], Group::Model);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(Group::ALL[app.settings_group], Group::Tools);
        assert_eq!(app.settings_field, SettingKey::Tools.index());
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(Group::ALL[app.settings_group], Group::Model);
        // Up/Down stay inside the page and wrap.
        app.handle_key(key(KeyCode::Up));
        let keys = SettingKey::in_group(Group::Model);
        assert_eq!(app.settings_field, keys.last().unwrap().index());
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.settings_field, keys.first().unwrap().index());
        // Paging forward from the last page wraps to the first.
        for _ in 0..Group::ALL.len() - 1 {
            app.handle_key(key(KeyCode::Tab));
        }
        assert_eq!(Group::ALL[app.settings_group], Group::Interface);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(Group::ALL[app.settings_group], Group::Model);
    }

    #[test]
    fn settings_panel_edits_and_saves() {
        let dir = crate::test_support::temp_dir("app-settings");
        let path = dir.join("config.json");
        let mut app = App::new(Settings::default(), PathBuf::from("/work"), path.clone());
        app.open_settings();

        for _ in 0..app.settings.model.len() {
            app.handle_key(key(KeyCode::Backspace));
        }
        for character in "deepseek-chat".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        // Model -> Profile -> Provider -> Base URL -> API Key, all on page 1.
        for _ in 0..4 {
            app.handle_key(key(KeyCode::Down));
        }
        for character in "sk-test".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        app.handle_key(key(KeyCode::Enter));

        assert!(!app.settings_open);
        assert_eq!(app.settings.model, "deepseek-chat");
        assert_eq!(app.settings.api_key, "sk-test");
        let saved = Settings::load_from(&path).unwrap();
        assert_eq!(saved.model, "deepseek-chat");
        assert_eq!(saved.api_key, "sk-test");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn escaping_settings_keeps_the_old_values() {
        let mut app = new_app();
        let original = app.settings.clone();
        app.open_settings();
        app.handle_key(key(KeyCode::Char('x')));
        app.handle_key(key(KeyCode::Esc));
        assert!(!app.settings_open);
        assert_eq!(app.settings, original);
    }

    #[test]
    fn invalid_settings_stay_open_with_an_error() {
        let dir = crate::test_support::temp_dir("app-settings-invalid");
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work"),
            dir.join("config.json"),
        );
        app.open_settings();
        // Model is the first field: clear it and try to save.
        for _ in 0..app.settings.model.len() {
            app.handle_key(key(KeyCode::Backspace));
        }
        app.handle_key(key(KeyCode::Enter));
        assert!(app.settings_open);
        assert!(app.settings_error.as_deref().unwrap().contains("model"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paste_goes_to_the_settings_field_when_the_panel_is_open() {
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work"),
            PathBuf::from("/work/config.json"),
        );
        app.open_settings();
        app.settings_field = SettingKey::ApiKey.index();
        app.handle_paste("sk-pasted\r\n");
        assert_eq!(
            app.settings_draft.field(SettingKey::ApiKey.index()),
            "sk-pasted"
        );
        assert!(app.input.is_empty());
        app.settings_open = false;
        app.handle_paste("hello");
        assert_eq!(app.input.text(), "hello");
    }

    #[test]
    fn settings_panel_saves_a_pasted_key() {
        let dir = crate::test_support::temp_dir("app-settings-paste");
        let path = dir.join("config.json");
        let mut app = App::new(Settings::default(), PathBuf::from("/work"), path.clone());
        app.open_settings();
        app.settings_field = SettingKey::ApiKey.index();
        app.handle_paste("sk-pasted-key");
        app.handle_key(key(KeyCode::Enter));
        assert!(!app.settings_open);
        assert_eq!(app.settings.api_key, "sk-pasted-key");
        assert_eq!(Settings::load_from(&path).unwrap().api_key, "sk-pasted-key");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompting_without_a_key_opens_settings() {
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("/work"),
            PathBuf::from("/work/config.json"),
        );
        app.handle_key(key(KeyCode::Char('h')));
        app.handle_key(key(KeyCode::Char('i')));
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert!(app.settings_open);
        assert!(app.settings_error.is_some());
        assert!(!app.running);
    }

    #[test]
    fn model_command_switches_and_saves() {
        let dir = crate::test_support::temp_dir("app-model");
        let path = dir.join("config.json");
        let mut app = App::new(
            Settings {
                api_key: "k".to_string(),
                ..Settings::default()
            },
            PathBuf::from("/work"),
            path.clone(),
        );
        app.input.insert_str("/model deepseek-flash");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert_eq!(app.settings.model, "deepseek-flash");
        assert_eq!(Settings::load_from(&path).unwrap().model, "deepseek-flash");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_command_without_argument_opens_the_picker() {
        let mut app = new_app();
        app.input.insert_str("/model");
        app.handle_key(key(KeyCode::Enter));
        assert!(app.model_picker.is_some());
        assert!(!app.settings_open);
    }

    #[test]
    fn restores_a_transcript_from_messages() {
        use wind_pi_base::ai::types::{AssistantMessage, Content, StopReason, ToolCall};
        let mut app = new_app();
        app.restore_transcript(&[
            Message::User {
                content: "hi".to_string(),
                images: Vec::new(),
                timestamp: 1,
            },
            Message::Assistant(AssistantMessage {
                content: vec![Content::ToolCall(ToolCall {
                    id: "call_1".to_string(),
                    name: "read".to_string(),
                    arguments: serde_json::json!({ "path": "a.txt" }),
                    arguments_error: None,
                })],
                provider: "test".to_string(),
                model: "m".to_string(),
                usage: wind_pi_base::ai::types::Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 2,
            }),
            Message::ToolResult {
                tool_call_id: "call_1".to_string(),
                tool_name: "read".to_string(),
                content: "body".to_string(),
                images: Vec::new(),
                is_error: false,
                timestamp: 3,
            },
        ]);
        assert_eq!(app.items.len(), 2);
        let Item::Tool { result, detail, .. } = &app.items[1] else {
            panic!("expected a tool item");
        };
        assert!(result.is_some());
        assert_eq!(detail, "body");
    }

    #[test]
    fn resume_panel_selects_a_session() {
        use wind_pi_base::session::SessionSummary;
        let mut app = new_app();
        app.open_resume_panel(vec![
            SessionSummary {
                path: PathBuf::from("/a.jsonl"),
                label: "a.jsonl".to_string(),
                id: "a".to_string(),
                name: Some("first".to_string()),
                messages: 2,
                modified_ms: 1,
            },
            SessionSummary {
                path: PathBuf::from("/b.jsonl"),
                label: "b.jsonl".to_string(),
                id: "b".to_string(),
                name: None,
                messages: 3,
                modified_ms: 2,
            },
        ]);
        app.handle_key(key(KeyCode::Down));
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::ResumeSession(PathBuf::from("/b.jsonl"))
        );
        assert!(app.resume.is_none());
    }

    #[test]
    fn resume_panel_filters_and_deletes_and_renames() {
        use wind_pi_base::session::SessionSummary;
        let mut app = new_app();
        let sessions = vec![
            SessionSummary {
                path: PathBuf::from("/a.jsonl"),
                label: "s".to_string(),
                id: "aaa".to_string(),
                name: Some("alpha".to_string()),
                messages: 1,
                modified_ms: 1,
            },
            SessionSummary {
                path: PathBuf::from("/b.jsonl"),
                label: "s".to_string(),
                id: "bbb".to_string(),
                name: Some("beta".to_string()),
                messages: 2,
                modified_ms: 2,
            },
        ];
        app.open_resume_panel(sessions);

        for character in "beta".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::ResumeSession(PathBuf::from("/b.jsonl"))
        );

        app.open_resume_panel(vec![SessionSummary {
            path: PathBuf::from("/a.jsonl"),
            label: "s".to_string(),
            id: "aaa".to_string(),
            name: Some("alpha".to_string()),
            messages: 1,
            modified_ms: 1,
        }]);
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Action::DeleteSession(PathBuf::from("/a.jsonl"))
        );

        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        for _ in 0.."alpha".len() {
            app.handle_key(key(KeyCode::Backspace));
        }
        for character in "renamed".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::RenameSession {
                path: PathBuf::from("/a.jsonl"),
                name: "renamed".to_string(),
            }
        );
    }

    #[test]
    fn tree_summary_command_checks_out_with_summary() {
        let mut app = new_app();
        app.input.insert_str("/tree-summary abcd1234");
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            Action::CheckoutWithSummary("abcd1234".to_string())
        );
    }

    #[test]
    fn input_supports_multiple_lines() {
        let mut input = Input::default();
        input.insert_str("ab\ncd");
        assert_eq!(input.text(), "ab\ncd");
        assert_eq!(input.cursor(), (1, 2));
        input.home();
        input.backspace();
        assert_eq!(input.text(), "abcd");
        assert_eq!(input.cursor(), (0, 2));
        input.insert_newline();
        assert_eq!(input.text(), "ab\ncd");
    }

    #[test]
    fn control_j_inserts_a_newline() {
        let mut app = new_app();
        app.handle_key(key(KeyCode::Char('a')));
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        app.handle_key(key(KeyCode::Char('b')));
        assert_eq!(app.input.text(), "a\nb");
        assert_eq!(app.input.cursor(), (1, 1));
    }

    #[test]
    fn paste_keeps_line_breaks_in_the_editor() {
        let mut app = new_app();
        app.handle_paste("one\r\ntwo");
        assert_eq!(app.input.text(), "one\ntwo");
    }

    #[test]
    fn completion_suggests_and_applies_commands() {
        let mut app = new_app();
        for character in "/he".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        assert!(app.completion.is_some());
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.input.text(), "/help");
        assert!(app.completion.is_none());
    }
}

#[cfg(test)]
mod approval_tests {
    use super::*;
    use tokio::sync::oneshot;

    const EMPTY: Result<ApprovalDecision, oneshot::error::TryRecvError> =
        Err(oneshot::error::TryRecvError::Empty);

    fn fresh_app() -> App {
        App::new(
            Settings::default(),
            PathBuf::from("."),
            PathBuf::from("config.json"),
        )
    }

    fn push_approval(
        mut app: App,
        tool: &str,
        risk: &str,
    ) -> (App, oneshot::Receiver<ApprovalDecision>) {
        let (tx, rx) = oneshot::channel();
        app.approvals.push_back(ApprovalRequest {
            tool: tool.to_string(),
            risk: risk.to_string(),
            summary: "test".to_string(),
            responder: tx,
        });
        (app, rx)
    }

    fn press(app: &mut App, key: KeyCode) {
        app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
    }

    #[test]
    fn y_allows_once_and_n_denies() {
        let (mut app, mut rx) = push_approval(fresh_app(), "scan_sqlmap", "high");
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(rx.try_recv(), Ok(ApprovalDecision::AllowOnce));
        assert!(app.approvals.is_empty());
        // Allowing one call grants nothing for the next one.
        assert!(app.grants.summary().is_none());

        let (mut app, mut rx) = push_approval(fresh_app(), "scan_sqlmap", "high");
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(rx.try_recv(), Ok(ApprovalDecision::Deny));
        assert!(app.approvals.is_empty());
    }

    #[test]
    fn o_allows_the_tool_for_the_session() {
        let (mut app, mut rx) = push_approval(fresh_app(), "scan_sqlmap", "high");
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(rx.try_recv(), Ok(ApprovalDecision::AllowTool));
        assert!(app.grants.allows_tool("scan_sqlmap"));
        // Only that tool, not the level.
        assert!(!app.grants.allows_tool("tmpl_scan"));
        assert_eq!(app.grants.ceiling(), None);
    }

    #[test]
    fn raising_the_ceiling_asks_a_second_time() {
        let (mut app, mut rx) = push_approval(fresh_app(), "scan_sqlmap", "high");
        press(&mut app, KeyCode::Char('a'));
        assert!(app.ceiling_confirm);
        assert_eq!(app.approvals.len(), 1);
        assert_eq!(rx.try_recv(), EMPTY);

        press(&mut app, KeyCode::Char('y'));
        assert!(!app.ceiling_confirm);
        assert_eq!(rx.try_recv(), Ok(ApprovalDecision::AllowCeiling));
        assert_eq!(app.grants.ceiling().as_deref(), Some("high"));
        assert!(app.approvals.is_empty());
    }

    #[test]
    fn cancelling_the_ceiling_confirmation_keeps_the_request() {
        let (mut app, mut rx) = push_approval(fresh_app(), "scan_sqlmap", "high");
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Esc);
        // Back to the ordinary panel: neither answered nor denied.
        assert!(!app.ceiling_confirm);
        assert_eq!(app.approvals.len(), 1);
        assert_eq!(rx.try_recv(), EMPTY);
        assert_eq!(app.grants.ceiling(), None);

        press(&mut app, KeyCode::Char('n'));
        assert_eq!(rx.try_recv(), Ok(ApprovalDecision::Deny));
    }

    #[test]
    fn a_second_request_waits_instead_of_replacing_the_first() {
        let (app, mut first) = push_approval(fresh_app(), "scan_sqlmap", "high");
        let (mut app, mut second) = push_approval(app, "tmpl_scan", "high");
        assert_eq!(app.approvals.len(), 2);

        // The first answer must not touch the second request.
        press(&mut app, KeyCode::Char('y'));
        assert_eq!(first.try_recv(), Ok(ApprovalDecision::AllowOnce));
        assert_eq!(second.try_recv(), EMPTY);
        assert_eq!(app.approvals.len(), 1);

        press(&mut app, KeyCode::Char('n'));
        assert_eq!(second.try_recv(), Ok(ApprovalDecision::Deny));
        assert!(app.approvals.is_empty());
    }

    #[test]
    fn unrelated_keys_keep_the_request() {
        let (mut app, mut rx) = push_approval(fresh_app(), "scan_sqlmap", "high");
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.approvals.len(), 1);
        assert_eq!(rx.try_recv(), EMPTY);
    }

    #[test]
    fn abort_denies_every_pending_approval() {
        let (app, mut first) = push_approval(fresh_app(), "scan_sqlmap", "high");
        let (mut app, mut second) = push_approval(app, "tmpl_scan", "high");
        app.cancel = Some(CancellationToken::new());
        app.abort();
        assert_eq!(first.try_recv(), Ok(ApprovalDecision::Deny));
        assert_eq!(second.try_recv(), Ok(ApprovalDecision::Deny));
        assert!(!app.ceiling_confirm);
        assert!(app.approvals.is_empty());
    }

    #[test]
    fn a_new_session_forgets_session_grants() {
        let mut app = fresh_app();
        app.grants.allow_tool("scan_sqlmap");
        app.grants.raise_ceiling("high");
        app.reset_transcript(None, None);
        assert!(app.grants.summary().is_none());
        assert!(!app.grants.allows_tool("scan_sqlmap"));
        assert_eq!(app.grants.ceiling(), None);
    }
}

#[cfg(test)]
mod question_tests {
    use super::*;
    use tokio::sync::oneshot;

    fn app_with_question(options: Vec<String>) -> (App, oneshot::Receiver<Option<String>>) {
        let mut app = App::new(
            Settings::default(),
            PathBuf::from("."),
            PathBuf::from("config.json"),
        );
        let (tx, rx) = oneshot::channel();
        app.question = Some(PendingQuestion {
            request: QuestionRequest {
                question: "Which file?".to_string(),
                options,
                responder: tx,
            },
            input: String::new(),
        });
        (app, rx)
    }

    #[test]
    fn typed_answers_are_submitted_with_enter() {
        let (mut app, mut rx) = app_with_question(vec![]);
        for character in "src/main.rs".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(rx.try_recv(), Ok(Some("src/main.rs".to_string())));
        assert!(app.question.is_none());
    }

    #[test]
    fn digits_pick_a_listed_option() {
        let (mut app, mut rx) = app_with_question(vec!["one".to_string(), "two".to_string()]);
        app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
        assert_eq!(rx.try_recv(), Ok(Some("two".to_string())));
        assert!(app.question.is_none());
    }

    #[test]
    fn escape_and_abort_dismiss_the_question() {
        let (mut app, mut rx) = app_with_question(vec!["one".to_string()]);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(rx.try_recv(), Ok(None));

        let (mut app, mut rx) = app_with_question(vec![]);
        app.cancel = Some(CancellationToken::new());
        app.abort();
        assert_eq!(rx.try_recv(), Ok(None));
    }
}

#[cfg(test)]
mod resource_tests {
    use super::*;

    fn app_with_resources() -> App {
        let dir = crate::test_support::temp_dir("app-resources");
        let config = dir.join("config");
        let cwd = dir.join("work");
        std::fs::create_dir_all(config.join("skills/helper")).unwrap();
        std::fs::create_dir_all(config.join("prompt-templates")).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(
            config.join("skills/helper/SKILL.md"),
            "---
description: helps
---
Follow the helper steps.",
        )
        .unwrap();
        std::fs::write(config.join("prompt-templates/review.md"), "Review {args}").unwrap();
        let resources = Resources::load(&wind_pi_feat::resources::LoadOptions {
            cwd: cwd.clone(),
            config_dir: config,
            enable_skills: true,
            enable_templates: true,
            skill_paths: Vec::new(),
            template_paths: Vec::new(),
            project: true,
        });
        let mut app = App::new(Settings::default(), cwd, PathBuf::from("config.json"));
        app.set_resources(resources);
        app
    }

    #[test]
    fn skill_commands_submit_the_skill_body() {
        let mut app = app_with_resources();
        let action = app.submit("/skill:helper".to_string());
        assert!(
            matches!(action, Action::Submit { ref text, .. } if text == "Follow the helper steps.")
        );
    }

    #[test]
    fn unknown_skills_are_reported() {
        let mut app = app_with_resources();
        assert_eq!(app.submit("/skill:missing".to_string()), Action::None);
    }

    #[test]
    fn prompt_templates_expand_arguments() {
        let mut app = app_with_resources();
        let action = app.submit("/review src".to_string());
        assert!(matches!(action, Action::Submit { ref text, .. } if text == "Review src"));
        let action = app.submit("/review".to_string());
        assert!(matches!(action, Action::Submit { ref text, .. } if text == "Review "));
    }

    #[test]
    fn completion_offers_skills_and_templates() {
        let mut app = app_with_resources();
        for character in "/rev".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        let items = app
            .completion
            .as_ref()
            .map(|completion| completion.items.clone());
        assert_eq!(items, Some(vec!["/review".to_string()]));
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;

    fn new_app() -> App {
        App::new(
            Settings::default(),
            PathBuf::from("."),
            PathBuf::from("config.json"),
        )
    }

    #[test]
    fn tree_command_opens_the_panel_and_enter_checks_out() {
        let mut app = new_app();
        app.open_tree(vec![wind_pi_base::session::TreeRow {
            id: "abcd1234".to_string(),
            depth: 0,
            kind: "user",
            summary: "hello".to_string(),
            on_branch: true,
        }]);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.tree.is_none());
    }

    #[test]
    fn tree_panel_filters_rows() {
        let mut app = new_app();
        app.open_tree(vec![
            wind_pi_base::session::TreeRow {
                id: "aaaa1111".to_string(),
                depth: 0,
                kind: "user",
                summary: "alpha".to_string(),
                on_branch: true,
            },
            wind_pi_base::session::TreeRow {
                id: "bbbb2222".to_string(),
                depth: 1,
                kind: "assistant",
                summary: "beta".to_string(),
                on_branch: true,
            },
        ]);
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        let rows = app.tree.as_ref().unwrap().filtered();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "bbbb2222");
    }

    #[test]
    fn tools_commands_parse_on_and_off() {
        let mut app = new_app();
        assert_eq!(
            app.submit("/tools off read,bash".to_string()),
            Action::SetTools {
                enabled: false,
                names: vec!["read".to_string(), "bash".to_string()],
            }
        );
        assert_eq!(
            app.submit("/tools on grep".to_string()),
            Action::SetTools {
                enabled: true,
                names: vec!["grep".to_string()],
            }
        );
        assert_eq!(app.submit("/tools".to_string()), Action::ListTools);
        assert_eq!(
            app.submit("/components".to_string()),
            Action::ListComponents
        );
        assert_eq!(
            app.submit("/plusin load wt.crypto".to_string()),
            Action::Plugin("load wt.crypto".to_string())
        );
        assert_eq!(
            app.submit("/plusin unload wt.crypto".to_string()),
            Action::Plugin("unload wt.crypto".to_string())
        );
    }

    #[test]
    fn trust_cd_and_mcp_commands_parse() {
        let mut app = new_app();
        assert_eq!(app.submit("/trust".to_string()), Action::TrustState);
        assert_eq!(app.submit("/trust on".to_string()), Action::SetTrust(true));
        assert_eq!(
            app.submit("/trust off".to_string()),
            Action::SetTrust(false)
        );
        assert_eq!(
            app.submit("/cd /tmp".to_string()),
            Action::ChangeDir("/tmp".to_string())
        );
        assert_eq!(app.submit("/mcp reload".to_string()), Action::McpReload);
        assert_eq!(
            app.submit("/fork abcd1234".to_string()),
            Action::ForkAt("abcd1234".to_string())
        );
    }

    #[test]
    fn memory_commands_parse_and_list() {
        let mut app = new_app();
        // Memory is off unless asked for: the list must say so rather than
        // pretend the store is empty.
        app.submit("/memory".to_string());
        let Item::Notice(text) = app.items.last().expect("a notice") else {
            panic!("expected a notice");
        };
        assert!(text.starts_with("Memory: off"), "{text}");

        assert_eq!(
            app.submit("/remember the API needs a token".to_string()),
            Action::Remember("the API needs a token".to_string())
        );
        assert_eq!(
            app.submit("/memory on".to_string()),
            Action::MemorySetEnabled(true)
        );
        assert_eq!(
            app.submit("/memory off".to_string()),
            Action::MemorySetEnabled(false)
        );
        assert_eq!(
            app.submit("/memory accept all".to_string()),
            Action::MemoryAccept("all".to_string())
        );
        assert_eq!(
            app.submit("/memory reject m0001".to_string()),
            Action::MemoryReject("m0001".to_string())
        );
        assert_eq!(
            app.submit("/memory forget m0002".to_string()),
            Action::MemoryForget("m0002".to_string())
        );
        // Incomplete commands stay in the UI with a usage line.
        assert_eq!(app.submit("/remember".to_string()), Action::None);
        assert_eq!(app.submit("/memory accept".to_string()), Action::None);
    }

    #[test]
    fn layered_memory_commands_read_each_layer() {
        use wind_pi_feat::memory::{store, DailyMemory, MemoryPaths, SessionMemory};

        let dir = crate::test_support::temp_dir("memory-layers");
        let mut app = App::new(Settings::default(), dir.clone(), dir.join("config.json"));
        let paths = MemoryPaths::for_cwd(&dir);

        let mut daily = DailyMemory::new("2026-12-12", 0);
        daily
            .highlights
            .push("lease merge keeps two instances apart".to_string());
        store::write_day(&paths, &daily).unwrap();
        let mut summary = SessionMemory::new("sess-1", 0);
        summary.goal = "finish the layered store".to_string();
        store::write_session(&paths, &summary).unwrap();
        app.session_path = Some(dir.join("sessions").join("sess-1.jsonl"));

        app.submit("/memory day 2026-12-12".to_string());
        let Item::Notice(text) = app.items.last().expect("a notice") else {
            panic!("expected a notice");
        };
        assert!(text.contains("lease merge"), "{text}");
        assert!(text.contains("2026-12-12"), "{text}");

        app.submit("/memory session".to_string());
        let Item::Notice(text) = app.items.last().expect("a notice") else {
            panic!("expected a notice");
        };
        assert!(text.contains("finish the layered store"), "{text}");

        app.submit("/session summary".to_string());
        let Item::Notice(text) = app.items.last().expect("a notice") else {
            panic!("expected a notice");
        };
        assert!(text.contains("finish the layered store"), "{text}");

        app.submit("/memory stats".to_string());
        let Item::Notice(text) = app.items.last().expect("a notice") else {
            panic!("expected a notice");
        };
        assert!(text.contains("L1 sessions"), "{text}");
        assert!(text.contains("1 day file(s)"), "{text}");

        app.submit("/memory recall lease".to_string());
        let Item::Notice(text) = app.items.last().expect("a notice") else {
            panic!("expected a notice");
        };
        assert!(text.contains("L2  2026-12-12"), "{text}");
        // Recall is what opens the L1/L2 door; the event loop performs the
        // prompt rebuild this action asks for.
        assert_eq!(
            app.submit("/memory recall lease".to_string()),
            Action::RecallMemory("lease".to_string())
        );

        // A hand-written highlight lands in the day file.
        app.submit("/memory note hand written line".to_string());
        let stored = store::read_day(
            &paths,
            &wind_pi_feat::memory::store::today(),
        );
        assert!(
            stored.highlights.iter().any(|line| line == "hand written line"),
            "{:?}",
            stored.highlights
        );

        assert_eq!(
            app.submit("/memory eval-now".to_string()),
            Action::MemoryEvalNow
        );
        assert_eq!(
            app.submit("/memory day 2026-12-12 edit".to_string()),
            Action::MemoryEditFile {
                path: store::day_path(&paths, "2026-12-12"),
                json: false,
            }
        );
        assert_eq!(
            app.submit("/session summary edit".to_string()),
            Action::MemoryEditFile {
                path: store::session_path(&paths, "sess-1"),
                json: true,
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remembering_a_fact_regenerates_the_prompt_section() {
        let dir = crate::test_support::temp_dir("memory-section");
        let mut app = new_app();
        app.set_memory(wind_pi_feat::memory::Memory::load(
            wind_pi_feat::memory::MemoryPaths::new(&dir, &dir.join("config")),
        ));
        app.settings.memory.inject_tokens = Some(1_000);
        assert!(
            app.memory
                .prompt_section(app.settings.memory.budget_tokens())
                .is_none()
        );
        app.memory
            .remember(
                "tests run with cargo test --lib",
                Vec::new(),
                "user",
                wind_pi_feat::memory::MemoryScope::Project,
            )
            .unwrap();
        let section = app
            .memory
            .prompt_section(app.settings.memory.budget_tokens())
            .expect("section");
        assert!(section.starts_with("<memory>"), "{section}");
        assert!(section.contains("cargo test --lib"), "{section}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_switch_shows_in_the_listing_and_stops_the_section() {
        let dir = crate::test_support::temp_dir("memory-switch-listing");
        let mut app = new_app();
        let paths = wind_pi_feat::memory::MemoryPaths::new(&dir, &dir.join("config"));
        // Started without `--memory`: the location is known, nothing is read.
        app.set_memory(wind_pi_feat::memory::Memory::inactive(paths));
        app.memory
            .remember(
                "a fact",
                Vec::new(),
                "user",
                wind_pi_feat::memory::MemoryScope::Project,
            )
            .unwrap_err();

        app.submit("/memory".to_string());
        let Item::Notice(text) = app.items.last().expect("a notice") else {
            panic!("expected a notice");
        };
        assert!(text.starts_with("Memory: off"), "{text}");
        assert!(text.contains("/memory on"), "{text}");

        app.memory
            .set_enabled(true)
            .expect("the store can be switched on");
        app.memory
            .remember(
                "a fact",
                Vec::new(),
                "user",
                wind_pi_feat::memory::MemoryScope::Project,
            )
            .expect("writable once on");
        assert!(app.memory.prompt_section(10_000).is_some());

        app.memory.set_enabled(false).expect("switch off");
        assert!(app.memory.prompt_section(10_000).is_none());
        app.submit("/memory".to_string());
        let Item::Notice(text) = app.items.last().expect("a notice") else {
            panic!("expected a notice");
        };
        assert!(text.starts_with("Memory: off"), "{text}");
        assert!(text.contains("stored: 1"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn theme_command_accepts_a_file_path() {
        let dir = crate::test_support::temp_dir("theme-command");
        let path = dir.join("custom.json");
        std::fs::write(&path, r##"{"accent":"#112233"}"##).unwrap();
        let mut app = new_app();
        app.submit(format!("/theme {}", path.display()));
        assert_eq!(
            app.theme.accent,
            ratatui::style::Color::Rgb(0x11, 0x22, 0x33)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod picker_tests {
    use super::*;

    fn new_app() -> App {
        App::new(
            Settings::default(),
            PathBuf::from("."),
            PathBuf::from("config.json"),
        )
    }

    #[test]
    fn model_command_opens_a_searchable_list() {
        let mut app = new_app();
        let action = app.submit("/model".to_string());
        assert_eq!(action, Action::None);
        let picker = app.model_picker.as_ref().expect("picker opens");
        // 全新安装没有已配置模型，直接开在预设列表上。
        assert_eq!(picker.mode, PickMode::Presets);
        assert!(!picker.models().is_empty());
    }

    #[test]
    fn typing_filters_and_enter_saves_the_model_as_a_profile() {
        let mut app = new_app();
        app.submit("/model".to_string());
        for character in "deepseek-reasoner".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        let picker = app.model_picker.as_ref().unwrap();
        assert_eq!(picker.models().len(), 1);
        assert_eq!(picker.current_model().unwrap().id, "deepseek-reasoner");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.model_picker.is_none());
        assert_eq!(app.settings.model, "deepseek-reasoner");
        // 端点跟着预设走，Key 留空等面板填：这正是以前缺的一步。
        assert_eq!(app.settings.base_url, "https://api.deepseek.com/v1");
        assert_eq!(app.settings.api_key, "");
        let profile = app.settings.active_profile().expect("profile created");
        assert_eq!(profile.model, "deepseek-reasoner");
        assert!(!profile.has_key());
        // 没 Key 就把面板停在 API Key 一行。
        assert!(app.settings_open);
        assert_eq!(app.settings_field, SettingKey::ApiKey.index());
    }

    #[test]
    fn models_with_a_filter_opens_prefiltered_and_escape_closes() {
        let mut app = new_app();
        app.submit("/models claude".to_string());
        let picker = app.model_picker.as_ref().unwrap();
        assert!(picker.models().iter().all(|model| {
            model.id.to_ascii_lowercase().contains("claude")
                || model.provider.to_ascii_lowercase().contains("claude")
        }));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.model_picker.is_none());
    }

    #[test]
    fn skills_and_mcp_commands_list_their_state() {
        let mut app = new_app();
        app.mcp = vec![wind_pi_host::mcp::ServerReport {
            name: "fs".to_string(),
            enabled: true,
            tools: 3,
            error: None,
        }];
        app.submit("/mcp".to_string());
        let notice = app
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::Notice(text) => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(notice.contains("fs"));
        assert!(notice.contains("3 tool(s)"));

        app.submit("/skills".to_string());
        let notice = app
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::Notice(text) => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(notice.contains("Skills:"));
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;

    fn new_app() -> App {
        App::new(
            Settings::default(),
            PathBuf::from("."),
            PathBuf::from("config.json"),
        )
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(app: &mut App, text: &str) {
        for character in text.chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
    }

    #[test]
    fn enter_applies_the_selected_completion() {
        let mut app = new_app();
        type_text(&mut app, "/thi");
        assert!(app.completion.is_some());
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.input.text(), "/thinking ");
        assert!(app.completion.is_none());
    }

    #[test]
    fn thinking_arguments_are_completed() {
        let mut app = new_app();
        type_text(&mut app, "/thinking ");
        let completion = app.completion.as_ref().expect("thinking candidates");
        assert_eq!(completion.items.len(), 7);
        assert_eq!(completion.items[0], "off");
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.input.text(), "/thinking minimal");
    }

    #[test]
    fn theme_and_model_arguments_are_completed() {
        let mut app = new_app();
        type_text(&mut app, "/theme d");
        assert!(app.completion.is_some());
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.input.text(), "/theme dark");

        let mut app = new_app();
        type_text(&mut app, "/model deepseek");
        assert!(app.completion.is_some());
    }

    #[test]
    fn resume_and_hotkeys_commands_are_available() {
        let mut app = new_app();
        type_text(&mut app, "/session resume");
        // Every panel form is offered while typing; Esc drops the popup so the
        // Enter below dispatches the command instead of completing it.
        assert!(app.completion.is_some());
        assert_eq!(app.handle_key(key(KeyCode::Esc)), Action::None);
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Resume);

        let mut app = new_app();
        type_text(&mut app, "/hotkeys");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert!(
            app.items
                .iter()
                .any(|item| matches!(item, Item::Notice(text) if text.contains("Ctrl+P")))
        );

        let mut app = new_app();
        type_text(&mut app, "/reload");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Reload);

        let mut app = new_app();
        type_text(&mut app, "/fork");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::Fork);
    }

    #[test]
    fn ctrl_p_cycles_models_and_shift_tab_cycles_thinking() {
        let dir = crate::test_support::temp_dir("model-cycle");
        let mut app = App::new(
            Settings {
                model: "gpt-4o-mini".to_string(),
                ..Settings::default()
            },
            dir.clone(),
            dir.join("config.json"),
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert_ne!(app.settings.model, "gpt-4o-mini");
        let before = app.settings.thinking.clone();
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT));
        assert_ne!(app.settings.thinking, before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ctrl_g_asks_for_the_external_editor() {
        let mut app = new_app();
        type_text(&mut app, "half a prompt");
        let action = app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        assert!(matches!(action, Action::ExternalEditor), "{action:?}");
        // The prompt stays in the input box: the editor result replaces it, it
        // never submits on its own.
        assert_eq!(app.input.text(), "half a prompt");
    }

    #[test]
    fn switching_profiles_replaces_the_endpoint_and_the_key() {
        let dir = crate::test_support::temp_dir("app-profiles");
        let mut settings = Settings {
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: "sk-deepseek".to_string(),
            ..Settings::default()
        };
        let cloud = wind_pi_base::profiles::ModelProfile::from_settings("deepseek", &settings);
        settings.upsert_profile(cloud, true);
        let mut local = wind_pi_base::profiles::ModelProfile::new("local-qwen", "qwen2.5-14b");
        local.base_url = Some("http://127.0.0.1:11434/v1".to_string());
        local.api_key = Some("ollama".to_string());
        local.context_tokens = Some(32_768);
        settings.upsert_profile(local, false);
        assert_eq!(settings.model_profile.as_deref(), Some("deepseek"));

        let mut app = App::new(settings, dir.clone(), dir.join("config.json"));
        app.submit("/models".to_string());
        let picker = app.model_picker.as_ref().expect("picker opens");
        assert_eq!(picker.mode, PickMode::Profiles);
        // 两条已配置模型 + 两个动作行。
        assert_eq!(picker.items(&app.settings).len(), 4);
        type_text(&mut app, "local");
        app.handle_key(key(KeyCode::Enter));
        assert!(app.model_picker.is_none());
        assert_eq!(app.settings.model_profile.as_deref(), Some("local-qwen"));
        assert_eq!(app.settings.model, "qwen2.5-14b");
        assert_eq!(app.settings.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(app.settings.api_key, "ollama");
        assert_eq!(app.settings.context_tokens, Some(32_768));
        // 切模型是持久化的：下次启动不用再手改 settings。
        let saved = Settings::load_from(&dir.join("config.json")).unwrap();
        assert_eq!(saved.model_profile.as_deref(), Some("local-qwen"));
        assert_eq!(saved.base_url, "http://127.0.0.1:11434/v1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_picker_offers_a_preset_and_a_custom_row() {
        let dir = crate::test_support::temp_dir("app-picker-actions");
        let mut settings = Settings::default();
        let profile = wind_pi_base::profiles::ModelProfile::new("mine", "deepseek-chat");
        settings.upsert_profile(profile, true);
        let mut app = App::new(settings, dir.clone(), dir.join("config.json"));
        app.submit("/models".to_string());
        let picker = app.model_picker.as_ref().unwrap();
        let items = picker.items(&app.settings);
        assert_eq!(items.len(), 3);
        assert_eq!(items.last(), Some(&PickItem::NewCustom));
        assert_eq!(items[items.len() - 2], PickItem::NewFromPreset);
        // “从预设新建”往预设列表里走，Esc 退回来。
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.model_picker.as_ref().unwrap().mode, PickMode::Presets);
        app.handle_key(key(KeyCode::Esc));
        let picker = app
            .model_picker
            .as_ref()
            .expect("back to configured models");
        assert_eq!(picker.mode, PickMode::Profiles);
        // 再 Esc 才关掉。
        app.handle_key(key(KeyCode::Esc));
        assert!(app.model_picker.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_profile_name_saves_the_current_values_from_the_panel() {
        let dir = crate::test_support::temp_dir("app-profile-panel");
        let path = dir.join("config.json");
        let mut settings = Settings {
            model: "qwen2.5-coder-7b".to_string(),
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            api_key: "local".to_string(),
            ..Settings::default()
        };
        settings.context_tokens = Some(32_768);
        let mut app = App::new(settings, dir.clone(), path.clone());
        app.open_settings();
        // Profile 一行在 Model 下面。
        app.handle_key(key(KeyCode::Down));
        type_text(&mut app, "local-vllm");
        app.handle_key(key(KeyCode::Enter));

        assert!(!app.settings_open);
        let saved = Settings::load_from(&path).unwrap();
        let profile = saved.active_profile().expect("profile saved");
        assert_eq!(profile.name, "local-vllm");
        assert_eq!(profile.model, "qwen2.5-coder-7b");
        assert_eq!(profile.endpoint(), Some("http://127.0.0.1:8000/v1"));
        assert_eq!(profile.context_tokens, Some(32_768));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_removes_a_configured_model_and_falls_back() {
        let dir = crate::test_support::temp_dir("app-profile-delete");
        let mut settings = Settings {
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: "sk-deepseek".to_string(),
            ..Settings::default()
        };
        let cloud = wind_pi_base::profiles::ModelProfile::from_settings("cloud", &settings);
        settings.upsert_profile(cloud, true);
        let mut local = wind_pi_base::profiles::ModelProfile::new("local", "qwen2.5-14b");
        local.base_url = Some("http://127.0.0.1:11434/v1".to_string());
        settings.upsert_profile(local, false);

        let mut app = App::new(settings, dir.clone(), dir.join("config.json"));
        app.submit("/models".to_string());
        // 高亮的第二条是 local；删掉它不影响当前生效的 cloud。
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Delete));
        assert_eq!(app.settings.profile_names(), vec!["cloud".to_string()]);
        assert_eq!(app.settings.model_profile.as_deref(), Some("cloud"));
        assert!(app.model_picker.is_some());

        // 删掉当前生效的那条：退回自定义，扁平字段保持原值。
        app.handle_key(key(KeyCode::Up));
        app.handle_key(key(KeyCode::Delete));
        assert!(app.settings.model_profiles.is_empty());
        assert!(app.settings.model_profile.is_none());
        assert_eq!(app.settings.model, "deepseek-chat");
        let saved = Settings::load_from(&dir.join("config.json")).unwrap();
        assert!(saved.model_profiles.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_without_assistant_message_reports_a_notice() {
        let mut app = new_app();
        type_text(&mut app, "/copy");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        assert!(app.items.iter().any(
            |item| matches!(item, Item::Notice(text) if text.contains("no assistant message"))
        ));
    }

    #[test]
    fn scoped_models_limit_cycling() {
        let dir = crate::test_support::temp_dir("scoped-models");
        let mut app = App::new(Settings::default(), dir.clone(), dir.join("config.json"));
        type_text(&mut app, "/scoped-models qwen");
        assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert_eq!(app.settings.model, "qwen-max");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn command_menu_lists_settings_and_quit() {
        let mut app = new_app();
        type_text(&mut app, "/");
        let completion = app.completion.as_ref().expect("command candidates");
        assert!(completion.items.iter().any(|item| item == "/settings"));
        assert!(completion.items.iter().any(|item| item == "/quit"));
    }

    #[test]
    fn a_scroll_binding_on_a_plain_character_still_scrolls() {
        let dir = crate::test_support::temp_dir("app-char-binding");
        let path = dir.join("keybindings.json");
        std::fs::write(&path, r#"{"app.scroll.pageDown": "n"}"#).unwrap();
        let (keys, warnings) = KeyBindings::load(&path);
        assert!(warnings.is_empty(), "{warnings:?}");
        let mut app = new_app();
        app.set_keybindings(keys);
        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(app.scroll, 10);
        assert!(
            app.input.text().is_empty(),
            "the prompt must not eat the key"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bound_session_verb_runs_the_session_form() {
        // `cmd.new` predates the move under `/session`. The id still works, and
        // it must run the command the panel owns rather than an unknown token.
        let dir = crate::test_support::temp_dir("app-session-binding");
        let path = dir.join("keybindings.json");
        std::fs::write(&path, r#"{"cmd.new": "ctrl+n"}"#).unwrap();
        let (keys, warnings) = KeyBindings::load(&path);
        assert!(warnings.is_empty(), "{warnings:?}");
        let mut app = new_app();
        app.set_keybindings(keys);
        let action = app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert_eq!(action, Action::NewSession);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_keys_scroll_the_transcript_while_completions_are_open() {
        let mut app = new_app();
        type_text(&mut app, "/thi");
        assert!(app.completion.is_some());
        app.handle_key(key(KeyCode::PageDown));
        assert_eq!(app.scroll, 10);
        assert!(app.completion.is_some(), "the list stays open");
    }
}

#[cfg(test)]
mod command_audit_tests {
    use super::*;

    fn new_app() -> App {
        App::new(
            Settings::default(),
            PathBuf::from("."),
            PathBuf::from("config.json"),
        )
    }

    fn notice_after(app: &mut App, text: &str) -> String {
        app.submit(text.to_string());
        app.items
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::Notice(text) => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Every name offered by completion must actually do something: a listed
    /// command that fell through would silently become a prompt to the model.
    #[test]
    fn every_listed_command_is_handled() {
        for command in COMMANDS {
            let mut app = new_app();
            let action = app.submit((*command).to_string());
            let unknown = app.items.iter().any(
                |item| matches!(item, Item::Notice(text) if text.starts_with("unknown command")),
            );
            assert!(!unknown, "{command} is listed but not handled");
            assert!(
                !matches!(action, Action::Submit { .. }),
                "{command} started a run instead of acting as a command"
            );
        }
    }

    #[test]
    fn bare_commands_that_need_an_argument_print_usage() {
        for command in ["/tree-summary", "/cd", "/remember", "/plusin"] {
            let notice = notice_after(&mut new_app(), command);
            assert!(
                notice.starts_with("usage:"),
                "{command} should explain its arguments, got {notice:?}"
            );
        }
    }

    #[test]
    fn session_subcommands_route_to_actions() {
        let mut app = new_app();
        assert_eq!(app.submit("/session list".to_string()), Action::SessionList);
        assert_eq!(
            app.submit("/session continue".to_string()),
            Action::SessionContinue
        );
        assert_eq!(
            app.submit("/session 2026-01-01_09-30_abc".to_string()),
            Action::SessionSwitch("2026-01-01_09-30_abc".to_string())
        );
        // The panel's own forms, each ending in the action it names.
        assert_eq!(app.submit("/session resume".to_string()), Action::Resume);
        assert_eq!(app.submit("/session new".to_string()), Action::NewSession);
        assert_eq!(app.submit("/session clone".to_string()), Action::Clone);
        assert_eq!(app.submit("/session share".to_string()), Action::Share);
        assert_eq!(
            app.submit("/session instances".to_string()),
            Action::ListInstances
        );
        assert_eq!(
            app.submit("/session rename nightly".to_string()),
            Action::SetName("nightly".to_string())
        );
        assert_eq!(
            app.submit("/session export out.html".to_string()),
            Action::Export(Some("out.html".to_string()))
        );
        assert_eq!(
            app.submit("/session import in.jsonl".to_string()),
            Action::Import("in.jsonl".to_string())
        );
    }

    #[test]
    fn a_session_reference_may_contain_spaces() {
        // Only a known word is a subcommand: everything else is a path, and a
        // path with spaces must still resolve instead of being split in two.
        let mut app = new_app();
        assert_eq!(
            app.submit("/session C:\\Users\\me\\my sessions\\a.jsonl".to_string()),
            Action::SessionSwitch("C:\\Users\\me\\my sessions\\a.jsonl".to_string())
        );
        // A subcommand word with a stray argument is a typo, not an id.
        assert_eq!(app.submit("/session new now".to_string()), Action::None);
    }

    #[test]
    fn the_session_panel_is_the_only_way_to_the_picker() {
        // `/resume` used to be a second entry point; it now goes through the
        // panel, so the two cannot drift.
        let mut app = new_app();
        assert_eq!(app.submit("/session resume".to_string()), Action::Resume);
        assert_eq!(app.submit("/session new".to_string()), Action::NewSession);
        let notice = notice_after(&mut app, "/resume");
        assert!(notice.contains("/session resume"), "got {notice:?}");
        // Bare `/session rename` asks instead of acting.
        assert_eq!(app.submit("/session rename".to_string()), Action::None);
        let notice = notice_after(&mut app, "/session rename");
        assert!(notice.contains("no name"), "got {notice:?}");
    }

    #[test]
    fn retired_top_level_verbs_point_at_the_session_panel() {
        // The eight removed commands must not fall through to a prompt: an
        // unrecognised `/word` with an argument used to become model input.
        let mut app = new_app();
        for text in [
            "/new",
            "/name",
            "/name nightly",
            "/clone",
            "/export",
            "/export out.html",
            "/import in.jsonl",
            "/share",
            "/instances",
            "/resume",
        ] {
            assert_eq!(app.submit(text.to_string()), Action::None, "{text}");
            let notice = notice_after(&mut app, text);
            assert!(notice.contains("/session"), "{text} => {notice:?}");
        }
    }

    #[test]
    fn session_summary_points_at_the_subcommands() {
        let notice = notice_after(&mut new_app(), "/session");
        assert!(notice.contains("/session list"), "got {notice:?}");
        assert!(notice.contains("/session continue"), "got {notice:?}");
        assert!(notice.contains("/session <id>"), "got {notice:?}");
        // The forms the panel took over are listed here, not in the flat help.
        for form in ["/session new", "/session rename", "/session resume"] {
            assert!(notice.contains(form), "{form} missing: {notice:?}");
        }
    }

    #[test]
    fn a_bare_session_import_explains_itself() {
        let notice = notice_after(&mut new_app(), "/session import");
        assert!(notice.starts_with("usage:"), "got {notice:?}");
    }

    #[test]
    fn session_arguments_complete_without_typing_them() {
        let mut app = new_app();
        for character in "/session ".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        let completion = app.completion.as_ref().expect("argument completion");
        assert_eq!(completion.kind, CompletionKind::Argument);
        assert_eq!(
            completion.items,
            vec![
                "list",
                "resume",
                "continue",
                "new",
                "rename",
                "clone",
                "export",
                "import",
                "share",
                "instances",
                "summary",
            ]
        );
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.input.text(), "/session list");
    }

    #[test]
    fn memory_arguments_complete_without_typing_them() {
        let mut app = new_app();
        for character in "/memory ".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        let completion = app.completion.as_ref().expect("argument completion");
        assert_eq!(completion.kind, CompletionKind::Argument);
        for expected in ["session", "day", "stats", "recall", "eval-now"] {
            assert!(
                completion.items.iter().any(|item| item == expected),
                "missing {expected}"
            );
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.input.text(), "/memory long");
    }
}
