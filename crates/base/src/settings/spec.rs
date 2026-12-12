//! The single registry of every configurable value.
//!
//! Both the TUI settings panel and `wind-pi config get/set` read and write
//! through here, so a new option is added once and shows up everywhere. Keys
//! follow the command-line spelling (`allow-host` → `allow-hosts`), which keeps
//! `wind-pi config set <option> <value>` predictable.
//!
//! The order of [`SettingKey::ALL`] must stay grouped: [`GROUP_ENDS`] maps an
//! index range to its group, and a test enforces the correspondence.

use std::collections::BTreeMap;
use std::str::FromStr;

use anyhow::{Result, bail};

use super::{ComponentLimitSetting, Settings, split_list};
use crate::profiles::ModelProfile;

/// Panel pages and `config keys` sections, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Model,
    Tools,
    Scope,
    Session,
    Memory,
    Interface,
}

impl Group {
    pub const ALL: [Group; 6] = [
        Group::Model,
        Group::Tools,
        Group::Scope,
        Group::Session,
        Group::Memory,
        Group::Interface,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Group::Model => "Model",
            Group::Tools => "Tools & extensions",
            Group::Scope => "Scope & permission",
            Group::Session => "Session & output",
            Group::Memory => "Memory",
            Group::Interface => "Interface",
        }
    }
}

/// What the value looks like, used for editing hints and `config keys`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Secret,
    Number,
    Bool,
    Enum(&'static [&'static str]),
    /// Comma- or semicolon-separated values.
    List,
    Path,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Secret => "secret",
            Kind::Number => "number",
            Kind::Bool => "bool",
            Kind::Enum(_) => "enum",
            Kind::List => "list",
            Kind::Path => "path",
        }
    }

    /// One-line editing hint for the settings panel.
    pub fn hint(self) -> String {
        match self {
            Kind::Bool => "true / false".to_string(),
            Kind::List => "comma-separated".to_string(),
            Kind::Enum(values) => values.join(" / "),
            Kind::Number => "0 = unset".to_string(),
            Kind::Path => "path".to_string(),
            Kind::Text | Kind::Secret => String::new(),
        }
    }
}

pub const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
pub const RISK_LEVELS: [&str; 5] = ["none", "low", "medium", "high", "critical"];
pub const MODES: [&str; 3] = ["text", "json", "rpc"];
pub const STORE_BACKENDS: [&str; 2] = ["jsonl", "sqlite"];
pub const REFLECTORS: [&str; 2] = ["rule", "none"];
pub const PLANNERS: [&str; 2] = ["static", "recursive"];
/// When the layered memory evaluator runs: per finished task, per turn, or not.
pub const EVAL_MODES: [&str; 3] = ["off", "task", "turn"];

/// Every configurable value, in group order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKey {
    // Model
    Model,
    ModelProfile,
    Provider,
    BaseUrl,
    ApiKey,
    ApiKeyCommand,
    MaxTokens,
    Temperature,
    Thinking,
    ContextTokens,
    MaxTurns,
    ScopedModels,
    CompactionEnabled,
    ReserveTokens,
    KeepRecent,
    Reflector,
    Planner,
    // Tools & extensions
    Tools,
    ExcludeTools,
    NoTools,
    NoBuiltinTools,
    Components,
    NoComponents,
    NoMcp,
    Skills,
    PromptTemplates,
    NoSkills,
    NoPromptTemplates,
    SystemPrompt,
    AppendSystemPrompt,
    NoContextFiles,
    Shell,
    Faces,
    // Scope & permission
    AllowHosts,
    AllowPrivate,
    AllowAny,
    AllowRisk,
    AllowDirs,
    ListenAny,
    NetProbe,
    Proxies,
    ProxyFile,
    ComponentLimits,
    Approve,
    // Session & output
    Workdir,
    SessionDir,
    Store,
    NoSession,
    Mode,
    // Memory
    MemoryEnabled,
    MemoryAutoWrite,
    MemoryInjectDaily,
    MemoryEvalMode,
    MemoryEvalEveryTurns,
    MemoryInjectTokens,
    MemoryLongTermTokens,
    MemorySessionTokens,
    MemoryDailyTokens,
    MemoryDaysToInject,
    MemoryInjectChars,
    // Interface
    Theme,
    FontSize,
    Verbose,
}

/// Index just past each group's last key. Must match [`SettingKey::ALL`].
const GROUP_ENDS: [usize; 6] = [17, 33, 44, 49, 60, 63];

impl SettingKey {
    pub const ALL: [SettingKey; 63] = [
        SettingKey::Model,
        SettingKey::ModelProfile,
        SettingKey::Provider,
        SettingKey::BaseUrl,
        SettingKey::ApiKey,
        SettingKey::ApiKeyCommand,
        SettingKey::MaxTokens,
        SettingKey::Temperature,
        SettingKey::Thinking,
        SettingKey::ContextTokens,
        SettingKey::MaxTurns,
        SettingKey::ScopedModels,
        SettingKey::CompactionEnabled,
        SettingKey::ReserveTokens,
        SettingKey::KeepRecent,
        SettingKey::Reflector,
        SettingKey::Planner,
        SettingKey::Tools,
        SettingKey::ExcludeTools,
        SettingKey::NoTools,
        SettingKey::NoBuiltinTools,
        SettingKey::Components,
        SettingKey::NoComponents,
        SettingKey::NoMcp,
        SettingKey::Skills,
        SettingKey::PromptTemplates,
        SettingKey::NoSkills,
        SettingKey::NoPromptTemplates,
        SettingKey::SystemPrompt,
        SettingKey::AppendSystemPrompt,
        SettingKey::NoContextFiles,
        SettingKey::Shell,
        SettingKey::Faces,
        SettingKey::AllowHosts,
        SettingKey::AllowPrivate,
        SettingKey::AllowAny,
        SettingKey::AllowRisk,
        SettingKey::AllowDirs,
        SettingKey::ListenAny,
        SettingKey::NetProbe,
        SettingKey::Proxies,
        SettingKey::ProxyFile,
        SettingKey::ComponentLimits,
        SettingKey::Approve,
        SettingKey::Workdir,
        SettingKey::SessionDir,
        SettingKey::Store,
        SettingKey::NoSession,
        SettingKey::Mode,
        SettingKey::MemoryEnabled,
        SettingKey::MemoryAutoWrite,
        SettingKey::MemoryInjectDaily,
        SettingKey::MemoryEvalMode,
        SettingKey::MemoryEvalEveryTurns,
        SettingKey::MemoryInjectTokens,
        SettingKey::MemoryLongTermTokens,
        SettingKey::MemorySessionTokens,
        SettingKey::MemoryDailyTokens,
        SettingKey::MemoryDaysToInject,
        SettingKey::MemoryInjectChars,
        SettingKey::Theme,
        SettingKey::FontSize,
        SettingKey::Verbose,
    ];

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|key| *key == self)
            .expect("every key is listed in ALL")
    }

    pub fn group(self) -> Group {
        let index = self.index();
        match GROUP_ENDS.iter().position(|end| index < *end) {
            Some(0) => Group::Model,
            Some(1) => Group::Tools,
            Some(2) => Group::Scope,
            Some(3) => Group::Session,
            Some(4) => Group::Memory,
            _ => Group::Interface,
        }
    }

    /// Keys shown on one panel page.
    pub fn in_group(group: Group) -> Vec<SettingKey> {
        Self::ALL
            .iter()
            .copied()
            .filter(|key| key.group() == group)
            .collect()
    }

    /// Keys that describe "which model" rather than how to run it. They are
    /// mirrored from the selected [`crate::profiles::ModelProfile`], so a panel
    /// save can write them back as one unit.
    pub fn binds_model(self) -> bool {
        matches!(
            self,
            SettingKey::Model
                | SettingKey::Provider
                | SettingKey::BaseUrl
                | SettingKey::ApiKey
                | SettingKey::ContextTokens
        )
    }

    /// The config-file name. Derived from the variant name so the list cannot
    /// drift, with one exception: the panel calls the cycling list `models`.
    pub fn id(self) -> String {
        if self == SettingKey::ScopedModels {
            return "models".to_string();
        }
        let debug = format!("{self:?}");
        let mut id = String::with_capacity(debug.len() + 4);
        for (index, ch) in debug.char_indices() {
            if ch.is_ascii_uppercase() {
                let previous = debug[..index].chars().next_back();
                if index > 0
                    && previous
                        .is_some_and(|prev| prev.is_ascii_lowercase() || prev.is_ascii_digit())
                {
                    id.push('-');
                }
                id.extend(ch.to_lowercase());
            } else {
                id.push(ch);
            }
        }
        id
    }

    /// Resolves `id`, accepting aliases carried over from earlier versions.
    pub fn parse(text: &str) -> Option<SettingKey> {
        let wanted = text.trim().to_ascii_lowercase().replace('_', "-");
        let wanted = match wanted.as_str() {
            "base-url" | "baseurl" => "base-url".to_string(),
            "api-key" | "apikey" | "key" => "api-key".to_string(),
            "profile" => "model-profile".to_string(),
            "scoped-models" => "models".to_string(),
            "compact" => "compaction-enabled".to_string(),
            // The singular spelling matches the command-line flag, so people can
            // type what they already know: `config set allow-host ...`.
            "allow-host" => "allow-hosts".to_string(),
            "allow-dir" => "allow-dirs".to_string(),
            "proxy" => "proxies".to_string(),
            "skill" => "skills".to_string(),
            "prompt-template" => "prompt-templates".to_string(),
            "exclude-tool" => "exclude-tools".to_string(),
            other => other.to_string(),
        };
        Self::ALL.iter().copied().find(|key| key.id() == wanted)
    }

    pub fn kind(self) -> Kind {
        match self {
            SettingKey::ApiKey => Kind::Secret,
            SettingKey::ApiKeyCommand => Kind::Text,
            SettingKey::Model
            | SettingKey::ModelProfile
            | SettingKey::Provider
            | SettingKey::BaseUrl
            | SettingKey::SystemPrompt
            | SettingKey::AppendSystemPrompt
            | SettingKey::Shell
            | SettingKey::NetProbe
            | SettingKey::Theme => Kind::Text,
            SettingKey::MaxTokens
            | SettingKey::Temperature
            | SettingKey::ContextTokens
            | SettingKey::MaxTurns
            | SettingKey::ReserveTokens
            | SettingKey::KeepRecent
            | SettingKey::MemoryEvalEveryTurns
            | SettingKey::MemoryInjectTokens
            | SettingKey::MemoryLongTermTokens
            | SettingKey::MemorySessionTokens
            | SettingKey::MemoryDailyTokens
            | SettingKey::MemoryDaysToInject
            | SettingKey::MemoryInjectChars
            | SettingKey::FontSize => Kind::Number,
            SettingKey::Thinking => Kind::Enum(&THINKING_LEVELS),
            SettingKey::AllowRisk => Kind::Enum(&RISK_LEVELS),
            SettingKey::Mode => Kind::Enum(&MODES),
            SettingKey::MemoryEvalMode => Kind::Enum(&EVAL_MODES),
            SettingKey::Store => Kind::Enum(&STORE_BACKENDS),
            SettingKey::Reflector => Kind::Enum(&REFLECTORS),
            SettingKey::Planner => Kind::Enum(&PLANNERS),
            SettingKey::Components
            | SettingKey::ProxyFile
            | SettingKey::Workdir
            | SettingKey::SessionDir => Kind::Path,
            SettingKey::ComponentLimits | SettingKey::Faces => Kind::List,
            SettingKey::Tools
            | SettingKey::ExcludeTools
            | SettingKey::Skills
            | SettingKey::PromptTemplates
            | SettingKey::AllowHosts
            | SettingKey::AllowDirs
            | SettingKey::Proxies
            | SettingKey::ScopedModels => Kind::List,
            _ => Kind::Bool,
        }
    }

    /// Short label for the settings panel.
    pub fn label(self) -> &'static str {
        match self {
            SettingKey::Model => "Model",
            SettingKey::ModelProfile => "Profile",
            SettingKey::Provider => "Provider",
            SettingKey::BaseUrl => "Base URL",
            SettingKey::ApiKey => "API Key",
            SettingKey::ApiKeyCommand => "API Key command",
            SettingKey::MaxTokens => "Max tokens",
            SettingKey::Temperature => "Temperature",
            SettingKey::Thinking => "Thinking",
            SettingKey::ContextTokens => "Context tokens",
            SettingKey::MaxTurns => "Max turns",
            SettingKey::ScopedModels => "Scoped models",
            SettingKey::CompactionEnabled => "Compaction",
            SettingKey::ReserveTokens => "Reserve tokens",
            SettingKey::KeepRecent => "Keep recent",
            SettingKey::Tools => "Tools",
            SettingKey::ExcludeTools => "Exclude tools",
            SettingKey::NoTools => "No tools",
            SettingKey::NoBuiltinTools => "No builtin tools",
            SettingKey::Components => "Components dir",
            SettingKey::NoComponents => "No components",
            SettingKey::NoMcp => "No MCP",
            SettingKey::Skills => "Skills",
            SettingKey::PromptTemplates => "Prompt templates",
            SettingKey::NoSkills => "No skills",
            SettingKey::NoPromptTemplates => "No templates",
            SettingKey::SystemPrompt => "System prompt",
            SettingKey::AppendSystemPrompt => "Append prompt",
            SettingKey::NoContextFiles => "No context files",
            SettingKey::Shell => "Shell",
            SettingKey::Faces => "Plugin faces",
            SettingKey::AllowHosts => "Allow hosts",
            SettingKey::AllowPrivate => "Allow private",
            SettingKey::AllowAny => "Allow any",
            SettingKey::AllowRisk => "Allow risk",
            SettingKey::AllowDirs => "Allow dirs",
            SettingKey::ListenAny => "Listen any",
            SettingKey::NetProbe => "Net probe",
            SettingKey::Proxies => "Proxies",
            SettingKey::ProxyFile => "Proxy file",
            SettingKey::ComponentLimits => "Component limits",
            SettingKey::Approve => "Approve project",
            SettingKey::Workdir => "Work dir",
            SettingKey::SessionDir => "Session dir",
            SettingKey::Reflector => "Reflector",
            SettingKey::Planner => "Planner",
            SettingKey::Store => "Session store",
            SettingKey::NoSession => "No session",
            SettingKey::Mode => "Mode",
            SettingKey::MemoryEnabled => "Memory",
            SettingKey::MemoryAutoWrite => "Auto L1/L2",
            SettingKey::MemoryInjectDaily => "Inject daily",
            SettingKey::MemoryEvalMode => "Eval mode",
            SettingKey::MemoryEvalEveryTurns => "Eval turns",
            SettingKey::MemoryInjectTokens => "Inject tokens",
            SettingKey::MemoryLongTermTokens => "Long-term tok",
            SettingKey::MemorySessionTokens => "Session tokens",
            SettingKey::MemoryDailyTokens => "Daily tokens",
            SettingKey::MemoryDaysToInject => "Days inject",
            SettingKey::MemoryInjectChars => "Inject chars",
            SettingKey::Theme => "Theme",
            SettingKey::FontSize => "Font size (px)",
            SettingKey::Verbose => "Verbose",
        }
    }

    /// Current value as text; an empty string means "not set".
    pub fn get(self, settings: &Settings) -> String {
        match self {
            SettingKey::Model => settings.model.clone(),
            SettingKey::ModelProfile => settings.model_profile.clone().unwrap_or_default(),
            SettingKey::Provider => settings.provider.clone().unwrap_or_default(),
            SettingKey::BaseUrl => settings.base_url.clone(),
            SettingKey::ApiKey => settings.api_key.clone(),
            SettingKey::ApiKeyCommand => settings.api_key_command.clone().unwrap_or_default(),
            SettingKey::MaxTokens => optional_number(settings.max_tokens),
            SettingKey::Temperature => optional_number(settings.temperature),
            SettingKey::Thinking => settings.thinking.clone().unwrap_or_default(),
            SettingKey::ContextTokens => optional_number(settings.context_tokens),
            SettingKey::MaxTurns => settings.max_turns.to_string(),
            SettingKey::ScopedModels => optional_list(&settings.scoped_models),
            SettingKey::CompactionEnabled => settings.compaction.enabled.to_string(),
            SettingKey::ReserveTokens => settings.compaction.reserve_tokens.to_string(),
            SettingKey::KeepRecent => settings.compaction.keep_recent_tokens.to_string(),
            SettingKey::Tools => optional_list(&settings.tools),
            SettingKey::ExcludeTools => optional_list(&settings.exclude_tools),
            SettingKey::NoTools => optional_flag(settings.no_tools),
            SettingKey::NoBuiltinTools => optional_flag(settings.no_builtin_tools),
            SettingKey::Components => settings.components.clone().unwrap_or_default(),
            SettingKey::NoComponents => optional_flag(settings.no_components),
            SettingKey::NoMcp => optional_flag(settings.no_mcp),
            SettingKey::Skills => optional_list(&settings.skills),
            SettingKey::PromptTemplates => optional_list(&settings.prompt_templates),
            SettingKey::NoSkills => optional_flag(settings.no_skills),
            SettingKey::NoPromptTemplates => optional_flag(settings.no_prompt_templates),
            SettingKey::SystemPrompt => settings.system_prompt.clone().unwrap_or_default(),
            SettingKey::AppendSystemPrompt => optional_list(&settings.append_system_prompt),
            SettingKey::NoContextFiles => optional_flag(settings.no_context_files),
            SettingKey::Shell => settings.shell.clone().unwrap_or_default(),
            SettingKey::AllowHosts => optional_list(&settings.allow_hosts),
            SettingKey::AllowPrivate => optional_flag(settings.allow_private),
            SettingKey::AllowAny => optional_flag(settings.allow_any),
            SettingKey::AllowRisk => settings.allow_risk.clone().unwrap_or_default(),
            SettingKey::AllowDirs => optional_list(&settings.allow_dirs),
            SettingKey::ListenAny => optional_flag(settings.listen_any),
            SettingKey::NetProbe => settings.net_probe.clone().unwrap_or_default(),
            SettingKey::Proxies => optional_list(&settings.proxies),
            SettingKey::ProxyFile => settings.proxy_file.clone().unwrap_or_default(),
            SettingKey::ComponentLimits => component_limits_text(settings),
            SettingKey::Faces => faces_text(settings),
            SettingKey::Approve => optional_flag(settings.approve),
            SettingKey::Workdir => settings.workdir.clone().unwrap_or_default(),
            SettingKey::SessionDir => settings.session_dir.clone().unwrap_or_default(),
            SettingKey::Store => settings.store.clone().unwrap_or_default(),
            SettingKey::Reflector => settings.reflector.clone().unwrap_or_default(),
            SettingKey::Planner => settings.planner.clone().unwrap_or_default(),
            SettingKey::NoSession => optional_flag(settings.no_session),
            SettingKey::Mode => settings.mode.clone().unwrap_or_default(),
            SettingKey::MemoryEnabled => settings.memory.enabled.to_string(),
            SettingKey::MemoryAutoWrite => settings.memory.auto_write_session_daily.to_string(),
            SettingKey::MemoryInjectDaily => settings.memory.inject_daily.to_string(),
            SettingKey::MemoryEvalMode => settings.memory.eval_mode.clone(),
            SettingKey::MemoryEvalEveryTurns => settings.memory.eval_every_turns.to_string(),
            // Both names read and write one budget; `long-term-tokens` is the
            // canonical spelling and `inject-tokens` the older one.
            SettingKey::MemoryInjectTokens | SettingKey::MemoryLongTermTokens => {
                optional_number(settings.memory.long_term_setting())
            }
            SettingKey::MemorySessionTokens => settings.memory.session_tokens.to_string(),
            SettingKey::MemoryDailyTokens => settings.memory.daily_tokens.to_string(),
            SettingKey::MemoryDaysToInject => settings.memory.days_to_inject.to_string(),
            SettingKey::MemoryInjectChars => settings.memory.inject_chars.to_string(),
            SettingKey::Theme => settings.theme.clone().unwrap_or_default(),
            SettingKey::FontSize => optional_number(settings.font_size),
            SettingKey::Verbose => optional_flag(settings.verbose),
        }
    }

    /// Validates `raw` and writes it. An empty value clears an optional field.
    pub fn set(self, settings: &mut Settings, raw: &str) -> Result<()> {
        match self {
            SettingKey::Model => required(&mut settings.model, raw, "model"),
            SettingKey::ModelProfile => set_profile(settings, raw),
            SettingKey::BaseUrl => required(&mut settings.base_url, raw, "base URL"),
            SettingKey::Provider => {
                let trimmed = raw.trim();
                settings.provider = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    None
                } else if let Some(preset) = crate::providers::find(trimmed) {
                    Some(preset.id.to_string())
                } else if matches!(
                    trimmed.to_ascii_lowercase().as_str(),
                    "openai" | "openai-compatible" | "anthropic" | "google" | "bedrock"
                ) {
                    Some(trimmed.to_ascii_lowercase())
                } else {
                    bail!(
                        "provider must be auto, a domestic preset ({}), openai, anthropic, google, or bedrock",
                        crate::providers::all()
                            .iter()
                            .map(|preset| preset.id)
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                };
                Ok(())
            }
            SettingKey::ApiKey => {
                settings.api_key = raw.trim().to_string();
                Ok(())
            }
            SettingKey::ApiKeyCommand => {
                let trimmed = raw.trim();
                settings.api_key_command = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                Ok(())
            }
            SettingKey::MaxTokens => number(&mut settings.max_tokens, raw, "max tokens"),
            SettingKey::Temperature => number(&mut settings.temperature, raw, "temperature"),
            SettingKey::Thinking => {
                optional_choice(&mut settings.thinking, raw, &THINKING_LEVELS, "thinking")
            }
            SettingKey::ContextTokens => {
                number(&mut settings.context_tokens, raw, "context tokens")
            }
            SettingKey::MaxTurns => {
                let mut value: Option<usize> = Some(settings.max_turns);
                number(&mut value, raw, "max turns")?;
                settings.max_turns = value.unwrap_or(super::DEFAULT_MAX_TURNS);
                Ok(())
            }
            SettingKey::ScopedModels => {
                list(&mut settings.scoped_models, raw);
                Ok(())
            }
            SettingKey::CompactionEnabled => {
                let mut value = Some(settings.compaction.enabled);
                flag(&mut value, raw)?;
                settings.compaction.enabled = value.unwrap_or(true);
                Ok(())
            }
            SettingKey::ReserveTokens => {
                let mut value = Some(settings.compaction.reserve_tokens);
                number(&mut value, raw, "reserve tokens")?;
                settings.compaction.reserve_tokens = value.unwrap_or_default();
                Ok(())
            }
            SettingKey::KeepRecent => {
                let mut value = Some(settings.compaction.keep_recent_tokens);
                number(&mut value, raw, "keep recent tokens")?;
                settings.compaction.keep_recent_tokens = value.unwrap_or_default();
                Ok(())
            }
            SettingKey::Tools => {
                list(&mut settings.tools, raw);
                Ok(())
            }
            SettingKey::ExcludeTools => {
                list(&mut settings.exclude_tools, raw);
                Ok(())
            }
            SettingKey::NoTools => flag(&mut settings.no_tools, raw),
            SettingKey::NoBuiltinTools => flag(&mut settings.no_builtin_tools, raw),
            SettingKey::Components => {
                optional_text(&mut settings.components, raw);
                Ok(())
            }
            SettingKey::NoComponents => flag(&mut settings.no_components, raw),
            SettingKey::NoMcp => flag(&mut settings.no_mcp, raw),
            SettingKey::Skills => {
                list(&mut settings.skills, raw);
                Ok(())
            }
            SettingKey::PromptTemplates => {
                list(&mut settings.prompt_templates, raw);
                Ok(())
            }
            SettingKey::NoSkills => flag(&mut settings.no_skills, raw),
            SettingKey::NoPromptTemplates => flag(&mut settings.no_prompt_templates, raw),
            SettingKey::SystemPrompt => {
                optional_text(&mut settings.system_prompt, raw);
                Ok(())
            }
            SettingKey::AppendSystemPrompt => {
                list(&mut settings.append_system_prompt, raw);
                Ok(())
            }
            SettingKey::NoContextFiles => flag(&mut settings.no_context_files, raw),
            SettingKey::Shell => {
                optional_text(&mut settings.shell, raw);
                Ok(())
            }
            SettingKey::AllowHosts => {
                list(&mut settings.allow_hosts, raw);
                Ok(())
            }
            SettingKey::AllowPrivate => flag(&mut settings.allow_private, raw),
            SettingKey::AllowAny => flag(&mut settings.allow_any, raw),
            SettingKey::AllowRisk => {
                optional_choice(&mut settings.allow_risk, raw, &RISK_LEVELS, "allow risk")
            }
            SettingKey::AllowDirs => {
                list(&mut settings.allow_dirs, raw);
                Ok(())
            }
            SettingKey::ListenAny => flag(&mut settings.listen_any, raw),
            SettingKey::NetProbe => {
                optional_text(&mut settings.net_probe, raw);
                Ok(())
            }
            SettingKey::Proxies => {
                list(&mut settings.proxies, raw);
                Ok(())
            }
            SettingKey::ProxyFile => {
                optional_text(&mut settings.proxy_file, raw);
                Ok(())
            }
            SettingKey::ComponentLimits => set_component_limits(settings, raw),
            SettingKey::Faces => set_faces(settings, raw),
            SettingKey::Approve => flag(&mut settings.approve, raw),
            SettingKey::Workdir => {
                optional_text(&mut settings.workdir, raw);
                Ok(())
            }
            SettingKey::SessionDir => {
                optional_text(&mut settings.session_dir, raw);
                Ok(())
            }
            SettingKey::Store => {
                optional_choice(&mut settings.store, raw, &STORE_BACKENDS, "store")
            }
            SettingKey::Reflector => {
                optional_choice(&mut settings.reflector, raw, &REFLECTORS, "reflector")
            }
            SettingKey::Planner => {
                optional_choice(&mut settings.planner, raw, &PLANNERS, "planner")
            }
            SettingKey::NoSession => flag(&mut settings.no_session, raw),
            SettingKey::Mode => optional_choice(&mut settings.mode, raw, &MODES, "mode"),
            SettingKey::MemoryEnabled => memory_flag(&mut settings.memory.enabled, raw, false),
            SettingKey::MemoryAutoWrite => {
                memory_flag(&mut settings.memory.auto_write_session_daily, raw, true)
            }
            SettingKey::MemoryInjectDaily => {
                memory_flag(&mut settings.memory.inject_daily, raw, true)
            }
            SettingKey::MemoryEvalMode => {
                let mut value = Some(settings.memory.eval_mode.clone());
                optional_choice(&mut value, raw, &EVAL_MODES, "eval mode")?;
                settings.memory.eval_mode = value.unwrap_or_else(super::default_eval_mode);
                Ok(())
            }
            SettingKey::MemoryEvalEveryTurns => {
                let mut value = Some(settings.memory.eval_every_turns);
                number(&mut value, raw, "eval turns")?;
                settings.memory.eval_every_turns = value.unwrap_or_else(super::default_eval_every_turns);
                Ok(())
            }
            SettingKey::MemoryInjectTokens | SettingKey::MemoryLongTermTokens => {
                let mut value = settings.memory.long_term_setting();
                number(&mut value, raw, "long-term tokens")?;
                settings.memory.set_long_term_setting(value);
                Ok(())
            }
            SettingKey::MemorySessionTokens => {
                let mut value = Some(settings.memory.session_tokens);
                number(&mut value, raw, "session tokens")?;
                settings.memory.session_tokens = value.unwrap_or_else(super::default_session_tokens);
                Ok(())
            }
            SettingKey::MemoryDailyTokens => {
                let mut value = Some(settings.memory.daily_tokens);
                number(&mut value, raw, "daily tokens")?;
                settings.memory.daily_tokens = value.unwrap_or_else(super::default_daily_tokens);
                Ok(())
            }
            SettingKey::MemoryDaysToInject => {
                let mut value = Some(settings.memory.days_to_inject);
                number(&mut value, raw, "days to inject")?;
                settings.memory.days_to_inject = value.unwrap_or_else(super::default_days_to_inject);
                Ok(())
            }
            SettingKey::MemoryInjectChars => {
                let mut value = Some(settings.memory.inject_chars);
                number(&mut value, raw, "inject chars")?;
                settings.memory.inject_chars = value.unwrap_or(super::DEFAULT_INJECT_CHARS);
                // The character budget only takes effect when no token budget
                // is set, so writing it clears the two that outrank it.
                settings.memory.inject_tokens = None;
                settings.memory.long_term_tokens = None;
                Ok(())
            }
            SettingKey::Theme => {
                optional_text(&mut settings.theme, raw);
                Ok(())
            }
            SettingKey::FontSize => {
                let mut value = settings.font_size;
                number(&mut value, raw, "font size")?;
                settings.font_size = value.filter(|size| *size > 0);
                Ok(())
            }
            SettingKey::Verbose => flag(&mut settings.verbose, raw),
        }
    }
}

fn optional_number<T: ToString>(value: Option<T>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

/// Placeholder for the `Profile` row: every configured name, plus a reminder
/// that an unknown name creates one.
pub fn profile_hint(settings: &Settings) -> String {
    let names = settings.profile_names();
    if names.is_empty() {
        return crate::profiles::PROFILE_HINT.to_string();
    }
    format!("{} (new name = create)", names.join(" / "))
}

/// `Profile`: 选中一条已配置模型，或用一个新名字把它变成一条。
///
/// 选已有条目会把它的端点、Key、上下文一起铺到扁平字段上；名字不存在时以
/// 当前这套值新建一条，面板于是能把"现在正在用的模型"直接存下来。
fn set_profile(settings: &mut Settings, raw: &str) -> Result<()> {
    let name = raw.trim();
    if name.is_empty() {
        settings.model_profile = None;
        return Ok(());
    }
    if name.chars().any(char::is_whitespace) {
        bail!("profile name must not contain whitespace: {name}");
    }
    if settings.select_profile(name) {
        return Ok(());
    }
    let profile = ModelProfile::from_settings(name, settings);
    settings.upsert_profile(profile, true);
    Ok(())
}

fn optional_list(value: &Option<Vec<String>>) -> String {
    value
        .as_ref()
        .map(|items| items.join(","))
        .unwrap_or_default()
}

fn optional_flag(value: Option<bool>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

/// Empty input clears the field; anything else is stored trimmed.
fn optional_text(target: &mut Option<String>, raw: &str) {
    let trimmed = raw.trim();
    *target = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
}

fn list(target: &mut Option<Vec<String>>, raw: &str) {
    let items = split_list(raw);
    *target = if items.is_empty() { None } else { Some(items) };
}

fn flag(target: &mut Option<bool>, raw: &str) -> Result<()> {
    *target = match raw.trim().to_ascii_lowercase().as_str() {
        "" => None,
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => bail!("{raw}: expected true or false"),
    };
    Ok(())
}

/// A plain `bool` (no "unset" state): an empty value restores `default`.
fn memory_flag(target: &mut bool, raw: &str, default: bool) -> Result<()> {
    *target = match raw.trim().to_ascii_lowercase().as_str() {
        "" => default,
        "true" | "1" | "yes" | "on" => true,
        "false" | "0" | "no" | "off" => false,
        _ => bail!("{raw}: expected true or false"),
    };
    Ok(())
}

fn number<T: FromStr + ToString>(target: &mut Option<T>, raw: &str, label: &str) -> Result<()> {
    let trimmed = raw.trim();
    *target = if trimmed.is_empty() {
        None
    } else {
        Some(
            trimmed
                .parse()
                .map_err(|_| anyhow::anyhow!("{label} must be a number"))?,
        )
    };
    Ok(())
}

fn required(target: &mut String, raw: &str, label: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("{label} must not be empty");
    }
    *target = trimmed.to_string();
    Ok(())
}

/// Accepts one of `values`; empty clears the field.
fn optional_choice(
    target: &mut Option<String>,
    raw: &str,
    values: &[&str],
    label: &str,
) -> Result<()> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        *target = None;
        return Ok(());
    }
    if !values.contains(&trimmed.as_str()) {
        bail!("{label} must be one of {}", values.join(", "));
    }
    *target = Some(trimmed);
    Ok(())
}

/// `id:instances:memory_mb`, repeated and comma-separated. Either number may be
/// blank, so `id:2`, `id::256`, and `id` are all meaningful.
fn set_component_limits(settings: &mut Settings, raw: &str) -> Result<()> {
    let entries = split_list(raw);
    if entries.is_empty() {
        settings.component_limits = None;
        return Ok(());
    }
    let mut limits = BTreeMap::new();
    for entry in entries {
        let mut parts = entry.split(':');
        let id = parts.next().unwrap_or_default().trim();
        if id.is_empty() {
            bail!("component limit needs an id: {entry}");
        }
        let instances = parse_optional_number(parts.next(), "instances")?;
        let memory_mb = parse_optional_number(parts.next(), "memory_mb")?;
        if parts.next().is_some() {
            bail!("component limit takes at most id:instances:memory_mb: {entry}");
        }
        limits.insert(
            id.to_string(),
            ComponentLimitSetting {
                instances,
                memory_mb,
            },
        );
    }
    settings.component_limits = Some(limits);
    Ok(())
}

/// `face=component-id`, comma/semicolon separated. Keys are kernel face names
/// (`store`, `planner`, ...); values are plugin ids from the manifest.
fn set_faces(settings: &mut Settings, raw: &str) -> Result<()> {
    let entries = split_list(raw);
    if entries.is_empty() {
        settings.faces = None;
        return Ok(());
    }
    let mut faces = BTreeMap::new();
    for entry in entries {
        let Some((face, id)) = entry.split_once('=') else {
            bail!("face needs `face=component-id`: {entry}");
        };
        let (face, id) = (face.trim(), id.trim());
        if face.is_empty() || id.is_empty() {
            bail!("face needs a name and a component id: {entry}");
        }
        faces.insert(face.to_string(), id.to_string());
    }
    settings.faces = Some(faces);
    Ok(())
}

fn faces_text(settings: &Settings) -> String {
    settings
        .faces
        .as_ref()
        .map(|faces| {
            faces
                .iter()
                .map(|(face, id)| format!("{face}={id}"))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default()
}

fn parse_optional_number(part: Option<&str>, label: &str) -> Result<Option<usize>> {
    match part.map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => value
            .parse()
            .map(Some)
            .map_err(|_| anyhow::anyhow!("{label} must be a whole number")),
    }
}

fn component_limits_text(settings: &Settings) -> String {
    let Some(limits) = &settings.component_limits else {
        return String::new();
    };
    limits
        .iter()
        .map(|(id, limit)| {
            format!(
                "{id}:{}:{}",
                limit
                    .instances
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                limit
                    .memory_mb
                    .map(|value| value.to_string())
                    .unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_round_trip() {
        let mut seen = std::collections::HashSet::new();
        for key in SettingKey::ALL {
            let id = key.id();
            assert!(seen.insert(id.clone()), "duplicate id: {id}");
            assert_eq!(SettingKey::parse(&id), Some(key), "parse back {id}");
        }
    }

    #[test]
    fn groups_cover_all_keys_in_order() {
        assert_eq!(GROUP_ENDS.len(), Group::ALL.len());
        let mut total = 0;
        for (index, group) in Group::ALL.iter().enumerate() {
            let count = SettingKey::in_group(*group).len();
            total += count;
            assert_eq!(total, GROUP_ENDS[index], "group {group:?} end");
        }
        assert_eq!(total, SettingKey::ALL.len());
    }

    #[test]
    fn every_key_reads_and_writes() {
        let mut settings = Settings::default();
        // Defaults must read back without inventing values.
        for key in SettingKey::ALL {
            key.get(&settings);
        }
        // Lists accept several separators and clear on empty.
        SettingKey::AllowHosts
            .set(&mut settings, "example.com, *.internal; 10.0.0.0/8")
            .unwrap();
        assert_eq!(
            settings.allow_hosts,
            Some(vec![
                "example.com".to_string(),
                "*.internal".to_string(),
                "10.0.0.0/8".to_string()
            ])
        );
        assert_eq!(
            SettingKey::AllowHosts.get(&settings),
            "example.com,*.internal,10.0.0.0/8"
        );
        SettingKey::AllowHosts.set(&mut settings, "").unwrap();
        assert_eq!(settings.allow_hosts, None);
    }

    #[test]
    fn memory_keys_round_trip_and_keep_their_defaults() {
        let mut settings = Settings::default();
        assert_eq!(
            SettingKey::MemoryEvalMode.get(&settings),
            settings.memory.eval_mode
        );
        SettingKey::MemoryEvalMode
            .set(&mut settings, "turn")
            .unwrap();
        assert_eq!(settings.memory.eval_mode, "turn");
        SettingKey::MemoryEvalMode.set(&mut settings, "sometimes").unwrap_err();
        // An empty value restores the default instead of clearing a `bool`.
        SettingKey::MemoryEvalMode.set(&mut settings, "").unwrap();
        assert_eq!(settings.memory.eval_mode, Settings::default().memory.eval_mode);

        SettingKey::MemoryEvalEveryTurns
            .set(&mut settings, "5")
            .unwrap();
        assert_eq!(settings.memory.eval_every_turns, 5);
        SettingKey::MemorySessionTokens
            .set(&mut settings, "700")
            .unwrap();
        assert_eq!(settings.memory.session_tokens, 700);
        assert_eq!(SettingKey::MemorySessionTokens.get(&settings), "700");
        SettingKey::MemoryDailyTokens.set(&mut settings, "900").unwrap();
        assert_eq!(settings.memory.daily_tokens, 900);
        SettingKey::MemoryDaysToInject.set(&mut settings, "4").unwrap();
        assert_eq!(settings.memory.days_to_inject, 4);
        // The long-term budget has an "unset" state.
        SettingKey::MemoryLongTermTokens
            .set(&mut settings, "1200")
            .unwrap();
        assert_eq!(settings.memory.long_term_tokens, Some(1200));
        SettingKey::MemoryLongTermTokens.set(&mut settings, "").unwrap();
        assert_eq!(settings.memory.long_term_tokens, None);

        // One budget, two names: either key writes both spellings, and either
        // key reads the number back, so setting one cannot leave the other
        // silently in charge.
        SettingKey::MemoryInjectTokens.set(&mut settings, "1500").unwrap();
        assert_eq!(settings.memory.long_term_tokens, Some(1500));
        assert_eq!(settings.memory.inject_tokens, Some(1500));
        assert_eq!(SettingKey::MemoryLongTermTokens.get(&settings), "1500");
        assert_eq!(settings.memory.budget_tokens(), 1500);
        SettingKey::MemoryLongTermTokens.set(&mut settings, "2000").unwrap();
        assert_eq!(SettingKey::MemoryInjectTokens.get(&settings), "2000");
        SettingKey::MemoryInjectTokens.set(&mut settings, "").unwrap();
        assert_eq!(settings.memory.long_term_setting(), None);

        // The legacy character budget is settable too, and writing it clears
        // the two token budgets that outrank it — otherwise the row would
        // accept a number that changes nothing.
        SettingKey::MemoryInjectChars.set(&mut settings, "8000").unwrap();
        assert_eq!(settings.memory.inject_chars, 8000);
        assert_eq!(settings.memory.inject_tokens, None);
        assert_eq!(settings.memory.long_term_tokens, None);
        assert_eq!(settings.memory.budget_tokens(), 2000);
        assert_eq!(SettingKey::MemoryInjectChars.get(&settings), "8000");
        SettingKey::MemoryInjectTokens.set(&mut settings, "1200").unwrap();
        assert_eq!(settings.memory.budget_tokens(), 1200);

        SettingKey::MemoryEnabled.set(&mut settings, "on").unwrap();
        assert!(settings.memory.enabled);
        asserting_bool_defaults(&mut settings);
    }

    fn asserting_bool_defaults(settings: &mut Settings) {
        let defaults = Settings::default().memory;
        SettingKey::MemoryEnabled.set(settings, "").unwrap();
        assert_eq!(settings.memory.enabled, defaults.enabled);
        SettingKey::MemoryAutoWrite.set(settings, "no").unwrap();
        assert!(!settings.memory.auto_write_session_daily);
        SettingKey::MemoryAutoWrite.set(settings, "").unwrap();
        assert_eq!(
            settings.memory.auto_write_session_daily,
            defaults.auto_write_session_daily
        );
        SettingKey::MemoryInjectDaily.set(settings, "no").unwrap();
        assert!(!settings.memory.inject_daily);
        SettingKey::MemoryInjectDaily.set(settings, "").unwrap();
        assert_eq!(settings.memory.inject_daily, defaults.inject_daily);
    }

    #[test]
    fn memory_is_its_own_panel_page() {
        let keys = SettingKey::in_group(Group::Memory);
        assert_eq!(keys.len(), 11);
        assert!(keys.contains(&SettingKey::MemoryEnabled));
        assert!(keys.contains(&SettingKey::MemoryInjectDaily));
        assert!(keys.contains(&SettingKey::MemorySessionTokens));
        // The extractor is the evaluator now, so there is exactly one switch
        // for "ask the model what to remember".
        assert!(SettingKey::parse("memory-extract").is_none());
        assert_eq!(SettingKey::MemoryEnabled.group(), Group::Memory);
        assert_eq!(Group::Memory.title(), "Memory");
    }

    #[test]
    fn flags_and_numbers_reject_bad_input() {
        let mut settings = Settings::default();
        assert!(SettingKey::AllowAny.set(&mut settings, "maybe").is_err());
        SettingKey::AllowAny.set(&mut settings, "yes").unwrap();
        assert_eq!(settings.allow_any, Some(true));
        SettingKey::AllowAny.set(&mut settings, "").unwrap();
        assert_eq!(settings.allow_any, None);
        assert!(SettingKey::MaxTokens.set(&mut settings, "lots").is_err());
        assert!(SettingKey::Model.set(&mut settings, "  ").is_err());
    }

    #[test]
    fn component_limits_round_trip() {
        let mut settings = Settings::default();
        SettingKey::ComponentLimits
            .set(&mut settings, "wt.sqlmap:2:256,wt.cve::512,wt.recon")
            .unwrap();
        let limits = settings.component_limits.clone().unwrap();
        assert_eq!(limits["wt.sqlmap"].instances, Some(2));
        assert_eq!(limits["wt.sqlmap"].memory_mb, Some(256));
        assert_eq!(limits["wt.cve"].instances, None);
        assert_eq!(limits["wt.cve"].memory_mb, Some(512));
        assert_eq!(limits["wt.recon"].instances, None);
        assert_eq!(
            SettingKey::ComponentLimits.get(&settings),
            "wt.cve::512,wt.recon::,wt.sqlmap:2:256"
        );
        assert!(
            SettingKey::ComponentLimits
                .set(&mut settings, "wt.x:1:2:3")
                .is_err()
        );
    }

    #[test]
    fn choices_are_validated() {
        let mut settings = Settings::default();
        assert!(SettingKey::Mode.set(&mut settings, "xml").is_err());
        SettingKey::Mode.set(&mut settings, "json").unwrap();
        assert_eq!(settings.mode.as_deref(), Some("json"));
        assert!(SettingKey::AllowRisk.set(&mut settings, "extreme").is_err());
        SettingKey::AllowRisk.set(&mut settings, "high").unwrap();
        assert_eq!(settings.allow_risk.as_deref(), Some("high"));
        SettingKey::Thinking.set(&mut settings, "MAX").unwrap();
        assert_eq!(settings.thinking.as_deref(), Some("max"));
    }
}
