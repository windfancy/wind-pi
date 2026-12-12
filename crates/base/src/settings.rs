//! Persistent agent settings: defaults, config file, environment overrides,
//! and the editable draft used by the TUI settings panel.

use std::collections::BTreeMap;
use std::env;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::compaction::CompactionSettings;
use crate::profiles::{DEFAULT_PROFILE_NAME, ModelProfile};
use crate::types::Model;

pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com/v1";
pub const DEFAULT_MODEL: &str = "deepseek-chat";
pub const DEFAULT_MAX_TURNS: usize = 0;

mod spec;
pub use spec::{Group, Kind, SettingKey, profile_hint};

/// Splits a comma- or semicolon-separated list, trimming blanks.
pub fn split_list(text: &str) -> Vec<String> {
    text.split([',', ';'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// Off by default: a memory that is wrong is worse than no memory, and it
/// costs prompt tokens on every request once it is on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemorySettings {
    /// Inject remembered facts into the system prompt.
    pub enabled: bool,
    /// Character budget of the `<memory>` section. Kept for old config files:
    /// it is converted to tokens at [`CHARS_PER_TOKEN`] and `inject_tokens`
    /// wins when it is set.
    pub inject_chars: usize,
    /// Token budget of the `<memory>` section.
    pub inject_tokens: Option<usize>,
    /// When to run the layered evaluator: `off`, `task` (default) or `turn`.
    /// This is the only switch: compaction, an ended session and a finished
    /// one-shot run all go through it, so there is no separate "extract" verb.
    #[serde(default = "default_eval_mode")]
    pub eval_mode: String,
    /// Turn interval when `eval_mode` is `turn`.
    #[serde(default = "default_eval_every_turns")]
    pub eval_every_turns: usize,
    /// Token cap for the long-term `<memory>` section.
    #[serde(default = "default_long_term_tokens")]
    pub long_term_tokens: Option<usize>,
    /// Token cap for the L1 session-memory section.
    #[serde(default = "default_session_tokens")]
    pub session_tokens: usize,
    /// Token cap for the L2 daily-memory section.
    #[serde(default = "default_daily_tokens")]
    pub daily_tokens: usize,
    /// How many recent days to inject when daily memory is requested.
    #[serde(default = "default_days_to_inject")]
    pub days_to_inject: usize,
    /// Whether L1/L2 are written automatically after a finished task.
    #[serde(default = "default_true")]
    pub auto_write_session_daily: bool,
    /// Whether the L2 day summary may be injected at all. L2 is only injected
    /// on an explicit recall, so this is a kill switch, not a schedule.
    #[serde(default = "default_true")]
    pub inject_daily: bool,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            inject_chars: DEFAULT_INJECT_CHARS,
            inject_tokens: None,
            eval_mode: default_eval_mode(),
            eval_every_turns: default_eval_every_turns(),
            long_term_tokens: None,
            session_tokens: default_session_tokens(),
            daily_tokens: default_daily_tokens(),
            days_to_inject: default_days_to_inject(),
            auto_write_session_daily: default_true(),
            inject_daily: default_true(),
        }
    }
}

fn default_eval_mode() -> String {
    "task".to_string()
}
fn default_eval_every_turns() -> usize {
    3
}
fn default_long_term_tokens() -> Option<usize> {
    None
}
fn default_session_tokens() -> usize {
    600
}
fn default_daily_tokens() -> usize {
    500
}
fn default_days_to_inject() -> usize {
    3
}
fn default_true() -> bool {
    true
}

impl MemorySettings {
    /// The `<memory>` budget in tokens.
    ///
    /// A character budget cannot be honoured for a Chinese store: one CJK
    /// character is about one token, so 4000 "characters" is 4000 tokens and
    /// four times the context the budget promised. The section is measured in
    /// tokens, and the old field is converted instead of trusted.
    pub fn budget_tokens(&self) -> usize {
        self.long_term_tokens
            .or(self.inject_tokens)
            .unwrap_or_else(|| (self.inject_chars / CHARS_PER_TOKEN).max(64))
    }

    /// The L3 budget as one setting: `long_term_tokens` is canonical and
    /// `inject_tokens` is the older name for the same number.
    pub fn long_term_setting(&self) -> Option<usize> {
        self.long_term_tokens.or(self.inject_tokens)
    }

    /// Writes both names so an older binary reads the same budget.
    pub fn set_long_term_setting(&mut self, value: Option<usize>) {
        self.long_term_tokens = value;
        self.inject_tokens = value;
    }
}

/// Default character budget of the `<memory>` prompt section.
pub const DEFAULT_INJECT_CHARS: usize = 4_000;

/// Characters per token for the legacy `inject_chars` conversion.
pub const CHARS_PER_TOKEN: usize = 4;

/// Everything the agent needs to talk to a provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// A domestic preset id (`deepseek`, `dashscope`, `zhipu`, ...), `openai`,
    /// `anthropic`, `google`, `bedrock`, or `auto`.
    pub provider: Option<String>,
    /// TUI theme name (`dark`, `light`, `none`).
    pub theme: Option<String>,
    /// Classic Windows console font height in pixels. Windows Terminal ignores
    /// this; the TUI reports that its font is terminal-managed.
    pub font_size: Option<u16>,
    /// Model patterns used by Ctrl+P cycling. None means all known models.
    pub scoped_models: Option<Vec<String>>,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    /// A command whose first output line is used as the API key when `api_key`
    /// is empty (`api-key-command`). Lets a vault or an expiring subscription
    /// token supply the key without this program knowing the flow. Never
    /// written back into the config file.
    pub api_key_command: Option<String>,
    /// The key as the command produced it.
    ///
    /// Only that exact key may be refreshed: an explicit key (file, flag,
    /// environment, or typed into the settings panel) must win over the helper,
    /// and re-running the helper would silently override it. Comparing the
    /// values, rather than remembering a flag, keeps that true even when the
    /// key is replaced after startup.
    #[serde(skip)]
    pub command_key: Option<String>,
    /// 已配置模型：每个条目自带模型名、端点、Key 与上下文窗口。
    /// 面板与 `/models` 只从这些条目里选，见 [`crate::profiles`]。
    pub model_profiles: Vec<ModelProfile>,
    /// 当前选中的已配置模型名；`None` 表示直接用下面的扁平字段（自定义）。
    pub model_profile: Option<String>,
    /// 扁平字段到条目的迁移只做一次：显式把条目删空后不再凭空重建。
    pub profiles_initialized: bool,
    /// Working directory used when `-C/--cwd` is not given. `None` keeps the
    /// directory wind-pi was started in.
    pub workdir: Option<String>,
    /// Empty means the provider default.
    pub max_tokens: Option<u32>,
    /// Empty means the provider default.
    pub temperature: Option<f32>,
    /// `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`.
    pub thinking: Option<String>,
    pub max_turns: usize,
    /// Request tokens kept below this window; empty uses the model catalog,
    /// 0 disables pruning and compaction.
    pub context_tokens: Option<u32>,
    pub compaction: CompactionSettings,
    /// Cross-session memory (off unless asked for).
    pub memory: MemorySettings,
    // --- agent behaviour (mirrors the matching command-line options) ---
    /// Tool patterns from `-t/--tools`. Command-line values replace this list.
    pub tools: Option<Vec<String>>,
    /// Tool patterns from `-xt/--exclude-tools`.
    pub exclude_tools: Option<Vec<String>>,
    pub no_tools: Option<bool>,
    pub no_builtin_tools: Option<bool>,
    /// WASM component directory (`--components`).
    pub components: Option<String>,
    pub no_components: Option<bool>,
    pub no_mcp: Option<bool>,
    /// Extra skill file/directory (`--skill`).
    pub skills: Option<Vec<String>>,
    /// Extra prompt template file/directory (`--prompt-template`).
    pub prompt_templates: Option<Vec<String>>,
    pub no_skills: Option<bool>,
    pub no_prompt_templates: Option<bool>,
    pub system_prompt: Option<String>,
    pub append_system_prompt: Option<Vec<String>>,
    pub no_context_files: Option<bool>,
    /// Shell used by the bash tool (also `WIND_PI_SHELL`).
    pub shell: Option<String>,
    // --- scope and permission ---
    /// Allowed hosts, `*.suffix`, or CIDR (`--allow-host`).
    pub allow_hosts: Option<Vec<String>>,
    pub allow_private: Option<bool>,
    pub allow_any: Option<bool>,
    /// `none` / `low` / `medium` / `high` / `critical` (`--allow-risk`).
    pub allow_risk: Option<String>,
    /// Directories generic file access is allowed under (`--allow-dir`).
    pub allow_dirs: Option<Vec<String>>,
    pub listen_any: Option<bool>,
    pub net_probe: Option<String>,
    pub proxies: Option<Vec<String>>,
    pub proxy_file: Option<String>,
    /// Per-component resource policy keyed by component id.
    pub component_limits: Option<BTreeMap<String, ComponentLimitSetting>>,
    /// Which plugin answers each core face (`store=builtin.sqlite,...`).
    /// Empty means every face uses its built-in default.
    pub faces: Option<BTreeMap<String, String>>,
    /// Whether this project is trusted without asking (`--approve`).
    pub approve: Option<bool>,
    // --- session and output ---
    /// Session storage directory (`--session-dir`).
    pub session_dir: Option<String>,
    /// Session backend (`--store`): `jsonl` or `sqlite`.
    pub store: Option<String>,
    /// Retry policy after a broken turn (`--reflector`): `rule` or `none`.
    pub reflector: Option<String>,
    /// Planning pass before the loop (`--planner`): `static` or `recursive`.
    pub planner: Option<String>,
    /// Run a structured analysis pass before decomposition (`--planner-analyze`).
    pub planner_analyze: Option<bool>,
    /// Execute objective acceptance checks (`--plan-verify`).
    pub plan_verify: Option<bool>,
    /// Enable the goal loop: re-plan when the objective is not met (`--goal`).
    pub goal_enabled: Option<bool>,
    /// Maximum plan revisions before the goal run stops (`--max-revisions`).
    pub max_revisions: Option<u32>,
    pub no_session: Option<bool>,
    /// `text` / `json` / `rpc` (`--mode`).
    pub mode: Option<String>,
    // --- interface ---
    pub verbose: Option<bool>,
}

/// One entry of `component_limits`, as stored in the config file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComponentLimitSetting {
    /// How many instances of this component may run at once.
    pub instances: Option<usize>,
    /// Memory ceiling per instance.
    pub memory_mb: Option<usize>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: None,
            theme: None,
            font_size: None,
            scoped_models: None,
            model: DEFAULT_MODEL.to_string(),
            base_url: DEFAULT_BASE_URL.to_string(),
            api_key: String::new(),
            api_key_command: None,
            command_key: None,
            model_profiles: Vec::new(),
            model_profile: None,
            profiles_initialized: false,
            workdir: None,
            max_tokens: None,
            temperature: None,
            thinking: None,
            max_turns: DEFAULT_MAX_TURNS,
            context_tokens: None,
            compaction: CompactionSettings::default(),
            memory: MemorySettings::default(),
            tools: None,
            exclude_tools: None,
            no_tools: None,
            no_builtin_tools: None,
            components: None,
            no_components: None,
            no_mcp: None,
            skills: None,
            prompt_templates: None,
            no_skills: None,
            no_prompt_templates: None,
            system_prompt: None,
            append_system_prompt: None,
            no_context_files: None,
            shell: None,
            allow_hosts: None,
            allow_private: None,
            allow_any: None,
            allow_risk: None,
            allow_dirs: None,
            listen_any: None,
            net_probe: None,
            proxies: None,
            proxy_file: None,
            component_limits: None,
            faces: None,
            approve: None,
            session_dir: None,
            store: None,
            reflector: None,
            planner: None,
            planner_analyze: None,
            plan_verify: None,
            goal_enabled: None,
            max_revisions: None,
            no_session: None,
            mode: None,
            verbose: None,
        }
    }
}

impl Settings {
    /// Loads the default config file; a missing file yields defaults.
    pub fn load() -> Result<Self> {
        Self::load_from(&Self::default_path())
    }

    /// Loads global settings and merges `<cwd>/.wind-pi/settings.json` over
    /// them, the same global-then-project layering the CLI uses.
    pub fn load_layered(cwd: &Path) -> Result<Self> {
        let settings = Self::load()?;
        let mut base = serde_json::to_value(&settings).context("could not encode settings")?;
        let project = project_settings_path(cwd);
        if project.exists() {
            let text = std::fs::read_to_string(&project)
                .with_context(|| format!("could not read {}", project.display()))?;
            let overlay: serde_json::Value = serde_json::from_str(&text)
                .with_context(|| format!("could not parse {}", project.display()))?;
            merge_json(&mut base, &overlay);
        }
        let mut settings: Settings =
            serde_json::from_value(base).context("could not merge settings")?;
        settings.normalize_profiles();
        Ok(settings)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let mut settings: Settings = serde_json::from_str(&text)
            .with_context(|| format!("could not parse {}", path.display()))?;
        settings.normalize_profiles();
        Ok(settings)
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::default_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self).context("could not encode settings")?;

        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(path)
                .with_context(|| format!("could not write {}", path.display()))?;
            file.write_all(text.as_bytes())
                .with_context(|| format!("could not write {}", path.display()))?;
            return Ok(());
        }

        #[cfg(not(unix))]
        {
            std::fs::write(path, text)
                .with_context(|| format!("could not write {}", path.display()))
        }
    }

    /// The config file path.
    ///
    /// `WIND_PI_HOME` names the directory directly. Otherwise the first
    /// writable candidate wins: the directory holding the executable (the
    /// release layout — `config.json`, `skills/`, `components/`, `sessions/`
    /// all sit beside the binary), then `~/.wind-pi`, then
    /// `%APPDATA%\wind-pi` on Windows, then the working directory — so a
    /// sandbox that blocks the home directory still finds a place to save.
    pub fn default_path() -> PathBuf {
        crate::paths::default_config_path()
    }

    /// Applies `WIND_PI_*` and `OPENAI_*` overrides for this process.
    pub fn apply_env(&mut self) {
        if let Some(value) = env_value(&["WIND_PI_PROVIDER"]) {
            self.provider = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_THEME"]) {
            self.theme = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_MODEL"]) {
            self.model = value;
        }
        if let Some(value) = env_value(&["WIND_PI_BASE_URL", "OPENAI_BASE_URL"]) {
            self.base_url = value;
        }
        if let Some(value) = env_value(&["WIND_PI_API_KEY", "OPENAI_API_KEY"]) {
            self.api_key = value;
        }
        if let Some(value) = env_value(&["WIND_PI_THINKING"]) {
            self.thinking = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_FONT_SIZE"]).and_then(|value| value.parse().ok())
        {
            self.font_size = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_MAX_TURNS"]).and_then(|value| value.parse().ok())
        {
            self.max_turns = value;
        }
        if let Some(value) =
            env_value(&["WIND_PI_CONTEXT_TOKENS"]).and_then(|value| value.parse().ok())
        {
            self.context_tokens = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_WORKDIR"]) {
            self.workdir = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_COMPONENTS"]) {
            self.components = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_SHELL"]) {
            self.shell = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_ALLOW_RISK"]) {
            self.allow_risk = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_ALLOW_HOST"]) {
            self.allow_hosts = Some(split_list(&value));
        }
        if let Some(value) = env_value(&["WIND_PI_ALLOW_DIR"]) {
            self.allow_dirs = Some(split_list(&value));
        }
        if let Some(value) = env_value(&["WIND_PI_MODE"]) {
            self.mode = Some(value);
        }
    }

    /// Resolves the API key from `api_key_command` when no key is configured.
    ///
    /// Runs once per process, before the first request. An explicit `api_key`
    /// (setting, flag or environment) always wins: the command is a fallback,
    /// not an override, so a bad helper cannot lock someone out of their own
    /// configuration. The key stays in memory; it is never written back.
    ///
    /// Returns the warning to print when the command fails. A failure is not
    /// fatal: the run continues and reports a missing key where it matters,
    /// which is a clearer error than "the credential helper broke".
    pub async fn resolve_api_key_command(&mut self) -> Option<String> {
        if !self.api_key.trim().is_empty() {
            return None;
        }
        let command = self.api_key_command.as_deref()?.trim().to_string();
        if command.is_empty() {
            return None;
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        match crate::tools::bash::capture_command(&command, &cwd).await {
            Ok(key) => {
                self.api_key = key.clone();
                self.command_key = Some(key);
                None
            }
            Err(error) => Some(format!("api-key-command failed: {error:#}")),
        }
    }

    /// The refresher a provider keeps, when the key came from the command.
    ///
    /// An explicit `api_key` never produces one: a rejected explicit key is a
    /// configuration mistake the user has to fix, and re-running a helper they
    /// did not ask for would hide it.
    pub fn key_refresh(&self, cwd: &std::path::Path) -> Option<crate::credentials::SharedKey> {
        if self.command_key.as_deref() != Some(self.api_key.as_str()) {
            return None;
        }
        let command = self.api_key_command.as_deref()?.trim();
        if command.is_empty() {
            return None;
        }
        Some(std::sync::Arc::new(crate::credentials::RefreshingKey::new(
            command,
            cwd.to_path_buf(),
            self.api_key.clone(),
        )))
    }

    pub fn to_model(&self) -> Model {
        Model {
            id: self.model.clone(),
            base_url: self.base_url.trim_end_matches('/').to_string(),
            api_key: self.api_key.clone(),
            max_tokens: self.max_tokens,
            temperature: self.temperature,
            thinking: self.thinking.clone(),
        }
    }

    /// Tokens the request transcript may use before old turns are dropped.
    ///
    /// An unknown model returns 0 (no pruning and no compaction): guessing a
    /// window either overruns small models or compacts large ones too early.
    /// Set `context_tokens` (or `--context-tokens`) to override.
    pub fn context_budget(&self) -> usize {
        match self.context_tokens {
            Some(0) => 0,
            Some(tokens) => tokens as usize,
            None => crate::models::ModelCatalog::global()
                .context_window(&self.model)
                .map_or(0, |window| window as usize),
        }
    }

    /// Estimated USD for `usage` under the current model; `None` when the
    /// catalog has no pricing for it.
    pub fn usage_cost(&self, usage: &crate::types::Usage) -> Option<f64> {
        crate::models::ModelCatalog::global()
            .find(&self.model)
            .and_then(|model| model.cost(usage))
    }

    /// Whether `model` is missing from the catalog, so the UI can explain why
    /// pruning and compaction stay off until a window is configured.
    pub fn model_window_unknown(&self) -> bool {
        self.context_tokens.is_none()
            && crate::models::ModelCatalog::global()
                .context_window(&self.model)
                .is_none()
    }

    // --- 已配置模型（model profiles） ---

    /// 当前选中的已配置模型。
    pub fn active_profile(&self) -> Option<&ModelProfile> {
        let name = self.model_profile.as_deref()?;
        self.model_profiles
            .iter()
            .find(|profile| profile.name.eq_ignore_ascii_case(name))
    }

    /// 把选中的条目铺到扁平字段上。改完 profile 之后必须调用一次。
    pub fn apply_active_profile(&mut self) {
        if let Some(profile) = self.active_profile().cloned() {
            profile.apply_to(self);
        }
    }

    /// 把扁平字段回写给选中的条目（面板保存、`config set` 之后调用）。
    pub fn sync_active_profile(&mut self) {
        let Some(name) = self.model_profile.clone() else {
            return;
        };
        // 先取一份条目再写回：读扁平字段和改条目都会借用 self。
        let mut captured = self
            .model_profiles
            .iter()
            .find(|profile| profile.name.eq_ignore_ascii_case(&name))
            .cloned();
        let Some(profile) = captured.as_mut() else {
            return;
        };
        profile.capture_from(self);
        if let Some(index) = self
            .model_profiles
            .iter()
            .position(|existing| existing.name.eq_ignore_ascii_case(&name))
        {
            self.model_profiles[index] = profile.clone();
        }
    }

    /// 选中一条已配置模型并铺到扁平字段上；未知名字返回 `false`。
    pub fn select_profile(&mut self, name: &str) -> bool {
        let name = name.trim();
        let Some(profile) = self
            .model_profiles
            .iter()
            .find(|profile| profile.name.eq_ignore_ascii_case(name))
            .cloned()
        else {
            return false;
        };
        profile.apply_to(self);
        true
    }

    /// 新增或覆盖一条（按名字，忽略大小写），返回实际使用的名字。
    pub fn upsert_profile(&mut self, mut profile: ModelProfile, activate: bool) -> String {
        self.profiles_initialized = true;
        let name = match self
            .model_profiles
            .iter()
            .position(|existing| existing.name.eq_ignore_ascii_case(&profile.name))
        {
            Some(index) => {
                let name = self.model_profiles[index].name.clone();
                profile.name = name.clone();
                self.model_profiles[index] = profile;
                name
            }
            None => {
                let name = profile.name.clone();
                self.model_profiles.push(profile);
                name
            }
        };
        if activate {
            self.model_profile = Some(name.clone());
            self.apply_active_profile();
        }
        name
    }

    /// 删掉一条；删的正好是选中的那条时退回自定义（扁平字段原样保留）。
    pub fn remove_profile(&mut self, name: &str) -> bool {
        let Some(index) = self
            .model_profiles
            .iter()
            .position(|profile| profile.name.eq_ignore_ascii_case(name.trim()))
        else {
            return false;
        };
        let removed = self.model_profiles.remove(index);
        self.profiles_initialized = true;
        if self
            .model_profile
            .as_deref()
            .is_some_and(|active| active.eq_ignore_ascii_case(&removed.name))
        {
            self.model_profile = None;
        }
        true
    }

    pub fn profile_names(&self) -> Vec<String> {
        self.model_profiles
            .iter()
            .map(|profile| profile.name.clone())
            .collect()
    }

    /// 老配置迁移：只有扁平字段、没有条目时，把它们折叠成一条 `default`。
    ///
    /// 只迁移一次（`profiles_initialized`），也只迁移"确实配过 Key"的配置：全新
    /// 安装（Key 为空）保持自定义状态，面板的 `Profile` 一行空着即可；显式把
    /// 条目删空之后不会再凭空造一条。选中的名字指向不存在的条目时退回自定义，
    /// 免得下次启动套用一条已经不存在的端点。
    pub fn normalize_profiles(&mut self) {
        if !self.profiles_initialized {
            self.profiles_initialized = true;
            if self.model_profiles.is_empty() && !self.api_key.trim().is_empty() {
                let profile = ModelProfile::from_settings(DEFAULT_PROFILE_NAME, self);
                self.model_profiles.push(profile);
                self.model_profile = Some(DEFAULT_PROFILE_NAME.to_string());
                return;
            }
        }
        if self.model_profiles.is_empty() {
            self.model_profile = None;
            return;
        }
        if self.model_profile.as_deref().is_some_and(|name| {
            !self
                .profile_names()
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name))
        }) {
            self.model_profile = None;
        }
    }
}

/// `<cwd>/.wind-pi/settings.json`.
fn project_settings_path(cwd: &Path) -> PathBuf {
    cwd.join(".wind-pi").join("settings.json")
}

fn env_value(names: &[&str]) -> Option<String> {
    names
        .iter()
        .filter_map(|name| env::var(name).ok())
        .find(|value| !value.trim().is_empty())
}

/// A text buffer per setting while the panel is open.
///
/// `base` is the settings the panel opened with: saving rewrites only the
/// fields the panel exposes, so options edited through `wind-pi config set`
/// survive a trip through the TUI.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsDraft {
    values: Vec<String>,
    base: Settings,
}

impl From<&Settings> for SettingsDraft {
    fn from(settings: &Settings) -> Self {
        Self {
            values: SettingKey::ALL
                .iter()
                .map(|key| key.get(settings))
                .collect(),
            base: settings.clone(),
        }
    }
}

impl SettingsDraft {
    pub fn field(&self, index: usize) -> &str {
        self.values.get(index).map_or("", String::as_str)
    }

    pub fn field_mut(&mut self, index: usize) -> &mut String {
        self.values
            .get_mut(index)
            .expect("settings field index is in range")
    }

    /// Validates every field and rebuilds the settings, keeping the values the
    /// panel does not show.
    ///
    /// `Profile` decides what the model rows mean: switching to another
    /// configured model replaces them with that entry's values (so the text
    /// still sitting there, which belongs to the old entry, is not written
    /// back), and a brand-new name creates one entry out of whatever the rows
    /// currently hold.
    pub fn to_settings(&self) -> Result<Settings> {
        let mut settings = self.base.clone();
        let target = self
            .values
            .get(SettingKey::ModelProfile.index())
            .map_or("", String::as_str)
            .trim()
            .to_string();
        let base_name = self.base.model_profile.clone().unwrap_or_default();
        let switching = target != base_name
            && !target.is_empty()
            && self
                .base
                .model_profiles
                .iter()
                .any(|profile| profile.name.eq_ignore_ascii_case(&target));
        for (index, key) in SettingKey::ALL.iter().enumerate() {
            if *key == SettingKey::ModelProfile {
                continue;
            }
            if switching && key.binds_model() {
                continue;
            }
            let raw = self.values.get(index).map_or("", String::as_str);
            key.set(&mut settings, raw)?;
        }
        if switching {
            settings.select_profile(&target);
        } else if target != base_name {
            if target.is_empty() {
                // 退回自定义：扁平字段就是当前值。
                settings.model_profile = None;
            } else {
                let profile = ModelProfile::from_settings(&target, &settings);
                settings.upsert_profile(profile, true);
            }
        } else if !target.is_empty() {
            settings.sync_active_profile();
        }
        Ok(settings)
    }
}

/// Recursively overlays JSON objects; scalars and arrays replace the base.
fn merge_json(base: &mut serde_json::Value, overlay: &serde_json::Value) {
    match (base, overlay) {
        (serde_json::Value::Object(base), serde_json::Value::Object(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(key) {
                    Some(existing) => merge_json(existing, value),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (base, overlay) => *base = overlay.clone(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_command_supplies_the_key_when_none_is_set() {
        let mut settings = Settings {
            api_key_command: Some("echo sk-from-command".to_string()),
            ..Settings::default()
        };
        assert_eq!(settings.resolve_api_key_command().await, None);
        assert_eq!(settings.api_key, "sk-from-command");
    }

    #[tokio::test]
    async fn an_explicit_key_is_never_overwritten() {
        // The command would fail, so any attempt to run it shows up as a warning.
        let mut settings = Settings {
            api_key: "sk-explicit".to_string(),
            api_key_command: Some("exit 1".to_string()),
            ..Settings::default()
        };
        assert_eq!(settings.resolve_api_key_command().await, None);
        assert_eq!(settings.api_key, "sk-explicit");
    }

    #[tokio::test]
    async fn a_failing_command_warns_and_leaves_the_key_empty() {
        let mut settings = Settings {
            api_key_command: Some("exit 1".to_string()),
            ..Settings::default()
        };
        let warning = settings
            .resolve_api_key_command()
            .await
            .expect("a failed helper is reported");
        assert!(warning.contains("api-key-command failed"), "{warning}");
        assert!(settings.api_key.is_empty());
    }

    #[tokio::test]
    async fn without_a_command_nothing_runs() {
        let mut settings = Settings::default();
        assert_eq!(settings.resolve_api_key_command().await, None);
        assert!(settings.api_key.is_empty());
    }

    #[test]
    fn the_executable_directory_comes_before_the_per_user_ones() {
        let dirs = crate::paths::config_dirs_for(
            Some(PathBuf::from("/app/wind-pi")),
            Some(PathBuf::from("/home/u")),
            Some(PathBuf::from("/home/u/.config")),
            Some(PathBuf::from("/work")),
        );
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/app/wind-pi"),
                PathBuf::from("/home/u/.wind-pi"),
                PathBuf::from("/home/u/.config/wind-pi"),
                PathBuf::from("/work/.wind-pi"),
            ]
        );
    }

    #[test]
    fn cargo_build_directories_are_not_adopted() {
        assert!(crate::paths::is_cargo_build_dir(Path::new(
            "/p/target/debug"
        )));
        assert!(crate::paths::is_cargo_build_dir(Path::new(
            "/p/target/release"
        )));
        assert!(crate::paths::is_cargo_build_dir(Path::new(
            "/p/target/debug/deps"
        )));
        assert!(!crate::paths::is_cargo_build_dir(Path::new("/p/wind-pi")));
        assert!(!crate::paths::is_cargo_build_dir(Path::new(
            "/p/target/thing/debug"
        )));
        // `debug` on its own is an ordinary directory name.
        assert!(!crate::paths::is_cargo_build_dir(Path::new("/p/debug")));
    }

    fn draft_with(values: &[(SettingKey, &str)]) -> SettingsDraft {
        let mut draft = SettingsDraft::from(&Settings::default());
        for (key, value) in values {
            *draft.field_mut(key.index()) = (*value).to_string();
        }
        draft
    }

    #[test]
    fn saves_and_loads_a_config_file() {
        let dir = crate::test_support::temp_dir("settings");
        let path = dir.join("config.json");
        let mut settings = Settings {
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: "sk-test".to_string(),
            max_tokens: Some(4096),
            temperature: Some(0.2),
            thinking: Some("high".to_string()),
            font_size: Some(16),
            workdir: Some("D:////work".to_string()),
            max_turns: 12,
            context_tokens: Some(64_000),
            allow_hosts: Some(vec!["example.com".to_string()]),
            allow_risk: Some("high".to_string()),
            component_limits: Some(std::collections::BTreeMap::from([(
                "wt.cve".to_string(),
                ComponentLimitSetting {
                    instances: Some(1),
                    memory_mb: Some(512),
                },
            )])),
            ..Settings::default()
        };
        // 写入前等价于加载后：迁移会把扁平字段折成一条 `default`。
        settings.normalize_profiles();
        settings.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path).unwrap(), settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_flat_config_migrates_into_one_profile() {
        let dir = crate::test_support::temp_dir("settings-migrate");
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"model":"qwen-plus","base_url":"https://dashscope.aliyuncs.com/compatible-mode/v1","api_key":"sk-qwen","provider":"dashscope"}"#,
        )
        .unwrap();
        let settings = Settings::load_from(&path).unwrap();
        assert_eq!(settings.model_profile.as_deref(), Some("default"));
        let profile = settings.active_profile().expect("migrated");
        assert_eq!(profile.model, "qwen-plus");
        assert_eq!(profile.api_key.as_deref(), Some("sk-qwen"));
        assert_eq!(profile.preset.as_deref(), Some("dashscope"));
        // 扁平字段仍然是生效值，迁移不改写它。
        assert_eq!(settings.model, "qwen-plus");
        assert_eq!(settings.context_budget(), 131_072);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fresh_config_keeps_the_custom_slot() {
        // 没配 Key 的全新安装不该凭空多出一条 profile。
        let dir = crate::test_support::temp_dir("settings-fresh");
        let path = dir.join("config.json");
        Settings::default().save_to(&path).unwrap();
        let settings = Settings::load_from(&path).unwrap();
        assert!(settings.model_profiles.is_empty());
        assert!(settings.model_profile.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profiles_select_apply_and_sync() {
        let mut settings = Settings::default();
        let mut local = crate::profiles::ModelProfile::new("local", "qwen2.5-14b");
        local.base_url = Some("http://127.0.0.1:11434/v1".to_string());
        local.api_key = Some("ollama".to_string());
        local.context_tokens = Some(32_768);
        settings.upsert_profile(local, true);
        assert_eq!(settings.model, "qwen2.5-14b");
        assert_eq!(settings.base_url, "http://127.0.0.1:11434/v1");

        // 面板改了字段：sync 写回选中的那条。
        settings.context_tokens = Some(16_384);
        settings.sync_active_profile();
        assert_eq!(
            settings.active_profile().unwrap().context_tokens,
            Some(16_384)
        );

        // 切到第二条：端点、Key、窗口整套跟着换。
        let cloud = crate::profiles::ModelProfile::from_settings(
            "deepseek",
            &Settings {
                model: "deepseek-chat".to_string(),
                base_url: "https://api.deepseek.com/v1".to_string(),
                api_key: "sk-deepseek".to_string(),
                ..Settings::default()
            },
        );
        settings.upsert_profile(cloud, false);
        assert!(settings.select_profile("deepseek"));
        assert_eq!(settings.base_url, "https://api.deepseek.com/v1");
        assert_eq!(settings.api_key, "sk-deepseek");
        assert!(!settings.select_profile("nope"));

        // 删掉当前这条就退回自定义，扁平字段不动。
        assert!(settings.remove_profile("deepseek"));
        assert!(settings.model_profile.is_none());
        assert_eq!(settings.model, "deepseek-chat");
    }

    #[test]
    fn draft_writes_the_rows_back_into_the_selected_profile() {
        let mut settings = Settings {
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: "sk-old".to_string(),
            ..Settings::default()
        };
        let profile = crate::profiles::ModelProfile::from_settings("deepseek", &settings);
        settings.upsert_profile(profile, true);

        let mut draft = SettingsDraft::from(&settings);
        *draft.field_mut(SettingKey::ApiKey.index()) = "sk-new".into();
        *draft.field_mut(SettingKey::ContextTokens.index()) = "65536".into();
        let saved = draft.to_settings().unwrap();
        let profile = saved.active_profile().expect("still selected");
        assert_eq!(profile.api_key.as_deref(), Some("sk-new"));
        assert_eq!(profile.context_tokens, Some(65_536));
        assert_eq!(saved.context_budget(), 65_536);
    }

    #[test]
    fn draft_switching_profiles_ignores_the_stale_rows() {
        let mut settings = Settings {
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: "sk-deepseek".to_string(),
            ..Settings::default()
        };
        let cloud = crate::profiles::ModelProfile::from_settings("deepseek", &settings);
        settings.upsert_profile(cloud, true);
        let mut local = crate::profiles::ModelProfile::new("local", "qwen2.5-14b");
        local.base_url = Some("http://127.0.0.1:11434/v1".to_string());
        local.api_key = Some("ollama".to_string());
        settings.upsert_profile(local, false);

        let mut draft = SettingsDraft::from(&settings);
        // 模型那几行还是上一条的值；面板里同时把 Profile 改成 local。
        *draft.field_mut(SettingKey::Model.index()) = "stale-model".into();
        *draft.field_mut(SettingKey::ModelProfile.index()) = "local".into();
        let saved = draft.to_settings().unwrap();
        assert_eq!(saved.model_profile.as_deref(), Some("local"));
        assert_eq!(saved.model, "qwen2.5-14b");
        assert_eq!(saved.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(saved.api_key, "ollama");
    }

    #[test]
    fn draft_creates_a_profile_from_a_new_name() {
        let settings = Settings {
            model: "qwen2.5-coder-7b".to_string(),
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            api_key: "local".to_string(),
            ..Settings::default()
        };
        let mut draft = SettingsDraft::from(&settings);
        *draft.field_mut(SettingKey::ModelProfile.index()) = "vllm".into();
        *draft.field_mut(SettingKey::ContextTokens.index()) = "32768".into();
        let saved = draft.to_settings().unwrap();
        let profile = saved.active_profile().expect("created");
        assert_eq!(profile.name, "vllm");
        assert_eq!(profile.model, "qwen2.5-coder-7b");
        assert_eq!(profile.endpoint(), Some("http://127.0.0.1:8000/v1"));
        assert_eq!(profile.context_tokens, Some(32_768));
        // 清空 Profile 就退回自定义，条目留在列表里。
        let mut draft = SettingsDraft::from(&saved);
        *draft.field_mut(SettingKey::ModelProfile.index()) = String::new();
        let custom = draft.to_settings().unwrap();
        assert!(custom.model_profile.is_none());
        assert_eq!(custom.model_profiles.len(), 1);
        assert_eq!(custom.model, "qwen2.5-coder-7b");
    }

    #[test]
    fn the_profile_key_selects_and_creates() {
        let mut settings = Settings {
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: "sk-deepseek".to_string(),
            ..Settings::default()
        };
        let cloud = crate::profiles::ModelProfile::from_settings("deepseek", &settings);
        settings.upsert_profile(cloud, true);
        SettingKey::ModelProfile
            .set(&mut settings, "local")
            .unwrap();
        assert_eq!(settings.model_profile.as_deref(), Some("local"));
        assert_eq!(settings.model_profiles.len(), 2);
        assert_eq!(settings.model, "deepseek-chat");
        SettingKey::ModelProfile
            .set(&mut settings, "deepseek")
            .unwrap();
        assert_eq!(settings.model_profile.as_deref(), Some("deepseek"));
        assert!(
            SettingKey::ModelProfile
                .set(&mut settings, "two words")
                .is_err()
        );
        SettingKey::ModelProfile.set(&mut settings, "").unwrap();
        assert!(settings.model_profile.is_none());
    }

    #[test]
    fn missing_file_yields_defaults() {
        let dir = crate::test_support::temp_dir("settings-missing");
        let settings = Settings::load_from(&dir.join("none.json")).unwrap();
        assert_eq!(settings, Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn draft_round_trips_settings() {
        let settings = Settings {
            model: "m".to_string(),
            base_url: "http://localhost:8000/v1".to_string(),
            api_key: "k".to_string(),
            max_tokens: Some(128),
            temperature: Some(0.5),
            thinking: Some("low".to_string()),
            font_size: Some(15),
            max_turns: 3,
            context_tokens: Some(32_000),
            tools: Some(vec!["read".to_string(), "grep".to_string()]),
            allow_dirs: Some(vec!["D:////db".to_string()]),
            ..Settings::default()
        };
        let draft = SettingsDraft::from(&settings);
        assert_eq!(draft.to_settings().unwrap(), settings);
    }

    #[test]
    fn draft_keeps_options_the_panel_does_not_show() {
        // Saving the panel must not reset values set through `config set`.
        let settings = Settings {
            proxies: Some(vec!["socks5://127.0.0.1:1080".to_string()]),
            no_mcp: Some(true),
            session_dir: Some("D:////sessions".to_string()),
            ..Settings::default()
        };
        let mut draft = SettingsDraft::from(&settings);
        *draft.field_mut(SettingKey::Model.index()) = "other-model".into();
        let saved = draft.to_settings().unwrap();
        assert_eq!(saved.model, "other-model");
        assert_eq!(saved.proxies, settings.proxies);
        assert_eq!(saved.no_mcp, Some(true));
        assert_eq!(saved.session_dir, settings.session_dir);
    }

    #[test]
    fn draft_rejects_invalid_numbers() {
        let draft = draft_with(&[
            (SettingKey::Model, "m"),
            (SettingKey::BaseUrl, "u"),
            (SettingKey::MaxTokens, "many"),
        ]);
        assert!(
            draft
                .to_settings()
                .unwrap_err()
                .to_string()
                .contains("max tokens")
        );
    }

    #[test]
    fn empty_numeric_fields_mean_provider_defaults() {
        let draft = draft_with(&[
            (SettingKey::Model, "m"),
            (SettingKey::BaseUrl, "u"),
            (SettingKey::Temperature, "  "),
        ]);
        let settings = draft.to_settings().unwrap();
        assert_eq!(settings.max_tokens, None);
        assert_eq!(settings.temperature, None);
        assert_eq!(settings.max_turns, DEFAULT_MAX_TURNS);
        assert_eq!(settings.context_tokens, None);
    }

    #[test]
    fn context_budget_defaults_and_disables() {
        let mut settings = Settings::default();
        // The default model (deepseek-chat) is in the built-in catalog, so its
        // window applies.
        assert_eq!(settings.context_budget(), 128_000);
        settings.context_tokens = Some(0);
        assert_eq!(settings.context_budget(), 0);
        settings.context_tokens = Some(8_000);
        assert_eq!(settings.context_budget(), 8_000);
        // Unknown models are never pruned on a guessed window.
        settings.context_tokens = None;
        settings.model = "some-unlisted-model".to_string();
        assert_eq!(settings.context_budget(), 0);
        assert!(settings.model_window_unknown());
    }

    #[test]
    fn defaults_track_the_first_domestic_preset() {
        let preset = crate::providers::default_preset();
        assert_eq!(DEFAULT_BASE_URL, preset.base_url);
        assert_eq!(DEFAULT_MODEL, crate::providers::default_model(preset));
        assert!(
            crate::models::ModelCatalog::from_models(crate::providers::catalog())
                .find(DEFAULT_MODEL)
                .is_some()
        );
    }

    #[test]
    fn draft_maps_provider_aliases_to_preset_ids() {
        let draft = draft_with(&[
            (SettingKey::Model, "qwen-plus"),
            (
                SettingKey::BaseUrl,
                "https://dashscope.aliyuncs.com/compatible-mode/v1",
            ),
            (SettingKey::Provider, "qwen"),
            (SettingKey::Workdir, "D:////src"),
        ]);
        let settings = draft.to_settings().unwrap();
        assert_eq!(settings.provider.as_deref(), Some("dashscope"));
        assert_eq!(settings.workdir.as_deref(), Some("D:////src"));
        let bogus = draft_with(&[(SettingKey::Provider, "bogus-vendor")]);
        assert!(
            bogus
                .to_settings()
                .unwrap_err()
                .to_string()
                .contains("provider must be")
        );
    }

    #[test]
    fn model_debug_hides_the_api_key() {
        let settings = Settings {
            api_key: "secret-value".to_string(),
            ..Settings::default()
        };
        let text = format!("{:?}", settings.to_model());
        assert!(!text.contains("secret-value"));
        assert!(text.contains("<redacted>"));
    }
}

#[cfg(test)]
mod layered_tests {
    use super::*;

    #[test]
    fn project_settings_override_global_fields() {
        let dir = crate::test_support::temp_dir("settings-layered");
        let project = dir.join(".wind-pi");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("settings.json"),
            r#"{"model":"project-model","max_turns":7}"#,
        )
        .unwrap();
        let settings = Settings::load_layered(&dir).unwrap();
        assert_eq!(settings.model, "project-model");
        assert_eq!(settings.max_turns, 7);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
