//! 已配置模型：一个模型连同它的端点、凭据与上下文。
//!
//! `Settings` 里的 `model` / `base_url` / `api_key` / `context_tokens` 是
//! "此刻生效的一套值"：换模型就得同时换掉四五个字段，换厂商再换回来还会把
//! 上一个厂商的 Key 冲掉，本地端点更是每次手填。`ModelProfile` 把这套值打包成
//! 具名条目，`settings.model_profiles` 存全部条目，`settings.model_profile`
//! 记住选中哪一条。
//!
//! 选中一条就把它的值**镜像**到扁平字段上，运行期仍然只读扁平字段，所以
//! `to_model()`、`context_budget()`、`usage_cost()` 这些下游不需要知道 profile
//! 的存在；反过来面板或 `config set` 改了扁平字段，`sync_active_profile()`
//! 再写回选中的条目，两边不会漂移。

use serde::{Deserialize, Serialize};

use crate::models::ModelInfo;
use crate::settings::Settings;

/// 迁移老配置时给唯一一条条目起的名字。
pub const DEFAULT_PROFILE_NAME: &str = "default";

/// 面板里 `Profile` 一行的占位提示。
pub const PROFILE_HINT: &str = "name (a new name creates one)";

/// 一个可切换的模型配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelProfile {
    /// 唯一名，也是 `/models` 与面板里显示的选择项。
    pub name: String,
    pub model: String,
    /// 来源厂商预设 id（`deepseek`、`dashscope`…）；自定义端点留空。仅供展示，
    /// 真正决定协议的是 `Settings::provider`。
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    /// `None` 表示沿用当前端点（自定义聚合端点这类没有固定 URL 的条目）。
    #[serde(default)]
    pub base_url: Option<String>,
    /// `None` 与 `Some("")` 都会清空扁平字段里的 Key：宁可让下一次请求报"缺
    /// Key"，也不要拿上一家厂商的 Key 去请求另一家的端点。
    #[serde(default)]
    pub api_key: Option<String>,
    /// 目录里查不到这个模型时的上下文窗口；`None` 表示信任模型目录。
    #[serde(default)]
    pub context_tokens: Option<u32>,
}

impl ModelProfile {
    pub fn new(name: &str, model: &str) -> Self {
        Self {
            name: name.trim().to_string(),
            model: model.trim().to_string(),
            preset: None,
            provider: None,
            base_url: None,
            api_key: None,
            context_tokens: None,
        }
    }

    /// 用当前扁平字段（自定义那一套值）建一条。
    pub fn from_settings(name: &str, settings: &Settings) -> Self {
        Self {
            name: name.trim().to_string(),
            model: settings.model.clone(),
            preset: settings
                .provider
                .as_deref()
                .and_then(crate::providers::find)
                .map(|preset| preset.id.to_string()),
            provider: settings.provider.clone(),
            base_url: Some(settings.base_url.clone()),
            api_key: Some(settings.api_key.clone()),
            context_tokens: settings.context_tokens,
        }
    }

    /// 用模型目录里的一条元数据建一条：端点与 Key 环境变量名取自厂商预设，
    /// Key 留空等用户填，上下文窗口留给目录（用户可在面板里覆盖）。
    pub fn from_catalog(model: &ModelInfo, existing: &[ModelProfile]) -> Self {
        let preset = crate::providers::find(&model.provider);
        Self {
            name: unique_name(&model.id, existing),
            model: model.id.clone(),
            preset: preset.map(|preset| preset.id.to_string()),
            provider: preset
                .map(|preset| preset.id.to_string())
                .or_else(|| Some(model.provider.clone()).filter(|value| !value.is_empty())),
            base_url: preset.map(|preset| preset.base_url.to_string()),
            api_key: None,
            context_tokens: None,
        }
    }

    /// 把条目铺到扁平字段上。
    pub fn apply_to(&self, settings: &mut Settings) {
        settings.model = self.model.clone();
        settings.provider = self.provider.clone();
        if let Some(base_url) = &self.base_url {
            settings.base_url = base_url.trim_end_matches('/').to_string();
        }
        settings.api_key = self.api_key.clone().unwrap_or_default();
        settings.context_tokens = self.context_tokens;
        settings.model_profile = Some(self.name.clone());
    }

    /// 从扁平字段读回（面板保存、`config set` 之后）。
    pub fn capture_from(&mut self, settings: &Settings) {
        self.model = settings.model.clone();
        self.provider = settings.provider.clone();
        self.base_url = Some(settings.base_url.clone());
        self.api_key = Some(settings.api_key.clone());
        self.context_tokens = settings.context_tokens;
        if self.preset.is_none() {
            self.preset = settings
                .provider
                .as_deref()
                .and_then(crate::providers::find)
                .map(|preset| preset.id.to_string());
        }
    }

    /// 实际请求用的端点；`None` 时用扁平字段里的值。
    pub fn endpoint(&self) -> Option<&str> {
        self.base_url.as_deref().filter(|value| !value.is_empty())
    }

    /// 条目的上下文窗口：自己的覆盖优先，其次模型目录。
    pub fn context_window(&self) -> Option<u32> {
        self.context_tokens
            .or_else(|| crate::models::ModelCatalog::global().context_window(&self.model))
    }

    pub fn has_key(&self) -> bool {
        self.api_key
            .as_deref()
            .is_some_and(|key| !key.trim().is_empty())
    }

    /// 面板/列表里的一句话摘要：`model @ endpoint · ctx 128k`。
    pub fn summary(&self) -> String {
        let mut summary = self.model.clone();
        if let Some(endpoint) = self.endpoint() {
            summary.push_str(" @ ");
            summary.push_str(endpoint);
        }
        if let Some(window) = self.context_window() {
            summary.push_str(&format!(" · ctx {}", compact_tokens(window as usize)));
        }
        if !self.has_key() {
            summary.push_str(" · no key");
        }
        summary
    }
}

/// `128000` → `128k`，与页脚和模型选择器里的写法一致。
pub fn compact_tokens(tokens: usize) -> String {
    if tokens >= 1_000_000 {
        let millions = tokens as f64 / 1_000_000.0;
        if (millions - millions.round()).abs() < 0.05 {
            format!("{millions:.0}M")
        } else {
            format!("{millions:.1}M")
        }
    } else if tokens >= 1_000 {
        let thousands = tokens as f64 / 1_000.0;
        if (thousands - thousands.round()).abs() < 0.05 {
            format!("{thousands:.0}k")
        } else {
            format!("{thousands:.1}k")
        }
    } else {
        tokens.to_string()
    }
}

/// 让 `base` 在 `existing` 里唯一：`deepseek-chat`、`deepseek-chat-2`、…
pub fn unique_name(base: &str, existing: &[ModelProfile]) -> String {
    let base = base.trim();
    let base = if base.is_empty() {
        DEFAULT_PROFILE_NAME
    } else {
        base
    };
    if !existing
        .iter()
        .any(|profile| profile.name.eq_ignore_ascii_case(base))
    {
        return base.to_string();
    }
    for suffix in 2..1000 {
        let candidate = format!("{base}-{suffix}");
        if !existing
            .iter()
            .any(|profile| profile.name.eq_ignore_ascii_case(&candidate))
        {
            return candidate;
        }
    }
    base.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    fn settings_with_key() -> Settings {
        Settings {
            model: "deepseek-chat".to_string(),
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: "sk-deepseek".to_string(),
            provider: Some("deepseek".to_string()),
            context_tokens: Some(65_536),
            ..Settings::default()
        }
    }

    #[test]
    fn captures_and_applies_the_flat_fields() {
        let settings = settings_with_key();
        let profile = ModelProfile::from_settings("deepseek", &settings);
        assert_eq!(profile.model, "deepseek-chat");
        assert_eq!(profile.endpoint(), Some("https://api.deepseek.com/v1"));
        assert_eq!(profile.preset.as_deref(), Some("deepseek"));
        assert!(profile.has_key());

        let mut other = Settings::default();
        profile.apply_to(&mut other);
        assert_eq!(other.model, "deepseek-chat");
        assert_eq!(other.api_key, "sk-deepseek");
        assert_eq!(other.context_tokens, Some(65_536));
        assert_eq!(other.model_profile.as_deref(), Some("deepseek"));
    }

    #[test]
    fn applying_a_key_less_profile_clears_the_previous_key() {
        // 本地端点常常没有 Key；绝不能把上一家厂商的 Key 发到 localhost。
        let mut settings = settings_with_key();
        let mut local = ModelProfile::new("local", "qwen2.5-14b");
        local.base_url = Some("http://127.0.0.1:11434/v1".to_string());
        local.context_tokens = Some(32_768);
        local.apply_to(&mut settings);
        assert_eq!(settings.api_key, "");
        assert_eq!(settings.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(settings.context_tokens, Some(32_768));
        assert_eq!(settings.context_budget(), 32_768);
        // 没给窗口又没有目录条目时，预算为 0（宁可不剪枝也不猜）
        local.context_tokens = None;
        local.apply_to(&mut settings);
        assert_eq!(settings.context_tokens, None);
        assert!(settings.model_window_unknown());
    }

    #[test]
    fn a_missing_base_url_keeps_the_current_endpoint() {
        let mut settings = settings_with_key();
        ModelProfile::new("custom", "my-model").apply_to(&mut settings);
        assert_eq!(settings.base_url, "https://api.deepseek.com/v1");
        assert_eq!(settings.model, "my-model");
    }

    #[test]
    fn catalog_entries_inherit_the_preset_endpoint() {
        let catalog = crate::models::ModelCatalog::global();
        let model = catalog.find("qwen-plus").unwrap();
        let profile = ModelProfile::from_catalog(model, &[]);
        assert_eq!(profile.name, "qwen-plus");
        assert_eq!(profile.preset.as_deref(), Some("dashscope"));
        assert_eq!(
            profile.endpoint(),
            Some("https://dashscope.aliyuncs.com/compatible-mode/v1")
        );
        assert_eq!(profile.context_window(), Some(131_072));
        assert!(!profile.has_key());
    }

    #[test]
    fn names_stay_unique() {
        let existing = vec![
            ModelProfile::new("deepseek-chat", "a"),
            ModelProfile::new("deepseek-chat-2", "b"),
        ];
        assert_eq!(unique_name("deepseek-chat", &existing), "deepseek-chat-3");
        assert_eq!(unique_name("qwen", &existing), "qwen");
        assert_eq!(unique_name("  ", &existing), DEFAULT_PROFILE_NAME);
        assert_eq!(unique_name("", &[]), DEFAULT_PROFILE_NAME);
    }

    #[test]
    fn summaries_name_the_endpoint_and_window() {
        let profile = ModelProfile::from_settings("deepseek", &settings_with_key());
        let summary = profile.summary();
        assert!(summary.contains("deepseek-chat"));
        assert!(summary.contains("api.deepseek.com"));
        assert!(summary.contains("ctx 65.5k"));
        assert!(!summary.contains("no key"));
        let keyless = ModelProfile::new("local", "llama3");
        assert!(keyless.summary().contains("no key"));
    }
}
