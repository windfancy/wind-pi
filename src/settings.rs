//! Persistent agent settings: defaults, config file, environment overrides,
//! and the editable draft used by the TUI settings panel.

use std::env;

use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::ai::types::Model;
use crate::compaction::CompactionSettings;

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_MODEL: &str = "gpt-4o-mini";
pub const DEFAULT_MAX_TURNS: usize = 0;

/// Fields shown in the settings panel, in order.
pub const SETTINGS_FIELDS: [&str; 15] = [
    "Model",
    "Base URL",
    "API Key",
    "Max tokens",
    "Temperature",
    "Max turns",
    "Context tokens",
    "Thinking",
    "Font size (px)",
    "Provider",
    "Theme",
    "Compaction",
    "Reserve tokens",
    "Keep recent",
    "Scoped models",
];

/// Everything the agent needs to talk to a provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `auto`, `openai`, `anthropic`, `google`, or `bedrock`.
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
            max_tokens: None,
            temperature: None,
            thinking: None,
            max_turns: DEFAULT_MAX_TURNS,
            context_tokens: None,
            compaction: CompactionSettings::default(),
        }
    }
}

impl Settings {
    /// Loads the default config file; a missing file yields defaults.
    pub fn load() -> Result<Self> {
        Self::load_from(&Self::default_path())
    }

    /// Loads global settings and merges `<cwd>/.wind-pi/settings.json` over
    /// them, like pi's global/project settings layering. A pre-rename
    /// `<cwd>/.pi-rust/settings.json` is still honored as a fallback.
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
        serde_json::from_value(base).context("could not merge settings")
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("could not read {}", path.display()))?;
        serde_json::from_str(&text)
            .with_context(|| format!("could not parse {}", path.display()))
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
            std::fs::write(path, text).with_context(|| format!("could not write {}", path.display()))
        }
    }

    /// The config file path.
    ///
    /// `WIND_PI_HOME` (or the legacy `PI_RUST_HOME`) names the directory
    /// directly. Otherwise the first writable candidate wins (`~/.wind-pi`,
    /// then `%APPDATA%\wind-pi` on Windows, then the working directory), so a
    /// sandbox that blocks the home directory still finds a place to save.
    pub fn default_path() -> PathBuf {
        if let Some(home) = env::var_os("WIND_PI_HOME").or_else(|| env::var_os("PI_RUST_HOME")) {
            return PathBuf::from(home).join("config.json");
        }
        let dirs = config_dirs();
        for dir in &dirs {
            if is_writable(dir) {
                return dir.join("config.json");
            }
        }
        dirs.into_iter()
            .next()
            .unwrap_or_default()
            .join("config.json")
    }

    /// Applies `WIND_PI_*` and `OPENAI_*` overrides for this process.
    /// Legacy `PI_RUST_*` names are still accepted as a fallback.
    pub fn apply_env(&mut self) {
        if let Some(value) = env_value(&["WIND_PI_PROVIDER", "PI_RUST_PROVIDER"]) {
            self.provider = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_THEME", "PI_RUST_THEME"]) {
            self.theme = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_MODEL", "PI_RUST_MODEL"]) {
            self.model = value;
        }
        if let Some(value) = env_value(&["WIND_PI_BASE_URL", "PI_RUST_BASE_URL", "OPENAI_BASE_URL"]) {
            self.base_url = value;
        }
        if let Some(value) = env_value(&["WIND_PI_API_KEY", "PI_RUST_API_KEY", "OPENAI_API_KEY"]) {
            self.api_key = value;
        }
        if let Some(value) = env_value(&["WIND_PI_THINKING", "PI_RUST_THINKING"]) {
            self.thinking = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_FONT_SIZE", "PI_RUST_FONT_SIZE"])
            .and_then(|value| value.parse().ok())
        {
            self.font_size = Some(value);
        }
        if let Some(value) = env_value(&["WIND_PI_MAX_TURNS", "PI_RUST_MAX_TURNS"])
            .and_then(|value| value.parse().ok())
        {
            self.max_turns = value;
        }
        if let Some(value) = env_value(&["WIND_PI_CONTEXT_TOKENS", "PI_RUST_CONTEXT_TOKENS"])
            .and_then(|value| value.parse().ok())
        {
            self.context_tokens = Some(value);
        }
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
    pub fn usage_cost(&self, usage: &crate::ai::types::Usage) -> Option<f64> {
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
}

/// Whether a file can actually be written in `dir`. An existing directory is
/// not enough: a blocked home directory looks writable until the first write.
fn is_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".write-probe-{}", std::process::id()));
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Candidate config directories, preferred first. The pre-rename `.pi-rust`
/// locations are appended so an existing setup keeps working (the new
/// `.wind-pi` locations are always tried first).
fn config_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home_dir() {
        dirs.push(home.join(".wind-pi"));
    }
    #[cfg(windows)]
    if let Some(appdata) = env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("wind-pi"));
    }
    #[cfg(not(windows))]
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
        dirs.push(PathBuf::from(xdg).join("wind-pi"));
    }
    if let Ok(cwd) = env::current_dir() {
        dirs.push(cwd.join(".wind-pi"));
    }
    let current = dirs.clone();
    dirs.extend(current.into_iter().map(|dir| legacy_dir(&dir)));
    dirs
}

/// Maps `<root>/.wind-pi` to `<root>/.pi-rust` (the pre-rename directory).
fn legacy_dir(dir: &Path) -> PathBuf {
    dir.with_file_name(".pi-rust")
}

/// `<cwd>/.wind-pi/settings.json`, falling back to the pre-rename
/// `<cwd>/.pi-rust/settings.json` when the new file is absent.
fn project_settings_path(cwd: &Path) -> PathBuf {
    let project = cwd.join(".wind-pi").join("settings.json");
    if project.exists() {
        return project;
    }
    let legacy = cwd.join(".pi-rust").join("settings.json");
    if legacy.exists() {
        return legacy;
    }
    project
}

fn env_value(names: &[&str]) -> Option<String> {
    names
        .iter()
        .filter_map(|name| env::var(name).ok())
        .find(|value| !value.trim().is_empty())
}

/// A text buffer per settings field while the panel is open.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsDraft {
    values: [String; SETTINGS_FIELDS.len()],
    compaction: CompactionSettings,
}

impl From<&Settings> for SettingsDraft {
    fn from(settings: &Settings) -> Self {
        let optional = |value: Option<String>| value.unwrap_or_default();
        Self {
            values: [
                settings.model.clone(),
                settings.base_url.clone(),
                settings.api_key.clone(),
                optional(settings.max_tokens.map(|value| value.to_string())),
                optional(settings.temperature.map(|value| value.to_string())),
                settings.max_turns.to_string(),
                optional(settings.context_tokens.map(|value| value.to_string())),
                settings.thinking.clone().unwrap_or_default(),
                optional(settings.font_size.map(|size| size.to_string())),
                settings.provider.clone().unwrap_or_default(),
                settings.theme.clone().unwrap_or_default(),
                if settings.compaction.enabled { "true".into() } else { "false".into() },
                settings.compaction.reserve_tokens.to_string(),
                settings.compaction.keep_recent_tokens.to_string(),
                settings.scoped_models.as_ref().map(|models| models.join(",")).unwrap_or_default(),
            ],
            compaction: settings.compaction.clone(),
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

    /// Validates the draft and builds settings; empty numeric fields mean unset.
    pub fn to_settings(&self) -> Result<Settings> {
        if self.values[0].trim().is_empty() {
            bail!("model must not be empty");
        }
        if self.values[1].trim().is_empty() {
            bail!("base URL must not be empty");
        }
        let max_tokens = parse_optional(&self.values[3], "max tokens")?;
        let temperature = parse_optional(&self.values[4], "temperature")?;
        let max_turns = match self.values[5].trim() {
            "" => DEFAULT_MAX_TURNS,
            value => value
                .parse()
                .context("max turns must be a whole number")?,
        };
        let context_tokens = parse_optional(&self.values[6], "context tokens")?;
        let font_size = parse_optional::<u16>(&self.values[8], "font size")?.filter(|size| *size > 0);
        let provider = match self.values[9].trim().to_ascii_lowercase().as_str() {
            "" | "auto" => None,
            value @ ("openai" | "anthropic" | "google" | "bedrock") => Some(value.to_string()),
            _ => bail!("provider must be auto, openai, anthropic, google, or bedrock"),
        };
        let theme = match self.values[10].trim() {
            "" => None,
            value => Some(value.to_string()),
        };
        let compaction_enabled = match self.values[11].trim().to_ascii_lowercase().as_str() {
            "" | "true" | "1" | "yes" | "on" => true,
            "false" | "0" | "no" | "off" => false,
            _ => bail!("compaction must be true or false"),
        };
        let reserve_tokens = match self.values[12].trim() {
            "" => self.compaction.reserve_tokens,
            value => value.parse().context("reserve tokens must be a whole number")?,
        };
        let keep_recent_tokens = match self.values[13].trim() {
            "" => self.compaction.keep_recent_tokens,
            value => value.parse().context("keep recent tokens must be a whole number")?,
        };
        let scoped_models = match self.values[14].trim() {
            "" | "all" => None,
            value => Some(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_string)
                    .collect(),
            ),
        };
        let thinking = match self.values[7].trim() {
            "" => None,
            value => {
                const LEVELS: [&str; 7] = [
                    "off", "minimal", "low", "medium", "high", "xhigh", "max",
                ];
                if !LEVELS.contains(&value) {
                    bail!(
                        "thinking must be one of off, minimal, low, medium, high, xhigh, max"
                    );
                }
                Some(value.to_string())
            }
        };
        Ok(Settings {
            model: self.values[0].trim().to_string(),
            base_url: self.values[1].trim().to_string(),
            api_key: self.values[2].trim().to_string(),
            max_tokens,
            temperature,
            thinking,
            max_turns,
            context_tokens,
            font_size,
            compaction: CompactionSettings {
                enabled: compaction_enabled,
                reserve_tokens,
                keep_recent_tokens,
            },
            provider,
            theme,
            scoped_models,
        })
    }
}

fn parse_optional<T: FromStr>(text: &str, label: &str) -> Result<Option<T>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse()
        .map(Some)
        .map_err(|_| anyhow::anyhow!("{label} must be a number"))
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

    #[test]
    fn saves_and_loads_a_config_file() {
        let dir = crate::test_support::temp_dir("settings");
        let path = dir.join("config.json");
        let settings = Settings {
            provider: None,
            theme: None,
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: "sk-test".to_string(),
            max_tokens: Some(4096),
            temperature: Some(0.2),
            thinking: Some("high".to_string()),
            font_size: Some(16),
            scoped_models: None,
            max_turns: 12,
            context_tokens: Some(64_000),
            compaction: CompactionSettings::default(),
        };
        settings.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path).unwrap(), settings);
        let _ = std::fs::remove_dir_all(&dir);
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
            provider: None,
            theme: None,
            model: "m".to_string(),
            base_url: "http://localhost:8000/v1".to_string(),
            api_key: "k".to_string(),
            max_tokens: Some(128),
            temperature: Some(0.5),
            thinking: Some("low".to_string()),
            font_size: Some(15),
            scoped_models: None,
            max_turns: 3,
            context_tokens: Some(32_000),
            compaction: CompactionSettings::default(),
        };
        let draft = SettingsDraft::from(&settings);
        assert_eq!(draft.to_settings().unwrap(), settings);
    }

    #[test]
    fn draft_rejects_invalid_numbers() {
        let mut draft = SettingsDraft {
            values: std::array::from_fn(|_| String::new()),
            compaction: CompactionSettings::default(),
        };
        draft.values[0] = "m".into();
        draft.values[1] = "u".into();
        draft.values[3] = "many".into();
        draft.values[5] = "5".into();
        draft.values[6] = "8".into();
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
        let mut draft = SettingsDraft {
            values: std::array::from_fn(|_| String::new()),
            compaction: CompactionSettings::default(),
        };
        draft.values[0] = "m".into();
        draft.values[1] = "u".into();
        draft.values[4] = "  ".into();
        let settings = draft.to_settings().unwrap();
        assert_eq!(settings.max_tokens, None);
        assert_eq!(settings.temperature, None);
        assert_eq!(settings.max_turns, DEFAULT_MAX_TURNS);
        assert_eq!(settings.context_tokens, None);
    }

    #[test]
    fn context_budget_defaults_and_disables() {
        let mut settings = Settings::default();
        // gpt-4o-mini is in the built-in catalog, so its window applies.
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
