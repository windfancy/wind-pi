//! Built-in model metadata and user overrides.
//!
//! The catalog supplies context windows for compaction and lets `/models`
//! list what is known. Unknown model IDs fall back to defaults.

use std::collections::HashMap;
use std::env;
use std::path::PathBuf;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// One model's capabilities.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub provider: String,
    pub context_window: u32,
    #[serde(default)]
    pub max_output: u32,
    #[serde(default)]
    pub reasoning: bool,
    /// USD per million input tokens.
    #[serde(default)]
    pub cost_input: f64,
    /// USD per million output tokens.
    #[serde(default)]
    pub cost_output: f64,
    /// USD per million cached input tokens.
    #[serde(default)]
    pub cost_cache_read: f64,
}

impl ModelInfo {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: &str,
        provider: &str,
        context_window: u32,
        max_output: u32,
        reasoning: bool,
        cost_input: f64,
        cost_output: f64,
        cost_cache_read: f64,
    ) -> Self {
        Self {
            id: id.to_string(),
            provider: provider.to_string(),
            context_window,
            max_output,
            reasoning,
            cost_input,
            cost_output,
            cost_cache_read,
        }
    }

    /// Estimated USD for one response; `None` when no pricing is known.
    pub fn cost(&self, usage: &crate::ai::types::Usage) -> Option<f64> {
        if self.cost_input == 0.0 && self.cost_output == 0.0 && self.cost_cache_read == 0.0 {
            return None;
        }
        let per_million = 1_000_000.0;
        Some(
            (usage.input as f64 * self.cost_input
                + usage.output as f64 * self.cost_output
                + usage.cache_read as f64 * self.cost_cache_read)
                / per_million,
        )
    }
}

/// Known models plus entries from `~/.wind-pi/models.json`.
pub struct ModelCatalog {
    models: Vec<ModelInfo>,
}

impl ModelCatalog {
    /// The process-wide catalog, loaded once.
    pub fn global() -> &'static ModelCatalog {
        static CATALOG: OnceLock<ModelCatalog> = OnceLock::new();
        CATALOG.get_or_init(Self::load)
    }

    pub fn from_models(models: Vec<ModelInfo>) -> Self {
        Self { models }
    }

    pub fn models(&self) -> &[ModelInfo] {
        &self.models
    }

    /// Looks up a model by ID or `provider/model`.
    pub fn find(&self, id: &str) -> Option<&ModelInfo> {
        let id = id.rsplit('/').next().unwrap_or(id);
        self.models
            .iter()
            .find(|model| model.id.eq_ignore_ascii_case(id))
    }

    pub fn context_window(&self, id: &str) -> Option<u32> {
        self.find(id).map(|model| model.context_window)
    }

    fn load() -> Self {
        let mut models = builtin_models();
        let mut by_id: HashMap<String, usize> = models
            .iter()
            .enumerate()
            .map(|(index, model)| (model.id.to_ascii_lowercase(), index))
            .collect();
        for model in user_models() {
            match by_id.get(&model.id.to_ascii_lowercase()) {
                Some(index) => models[*index] = model,
                None => {
                    by_id.insert(model.id.to_ascii_lowercase(), models.len());
                    models.push(model);
                }
            }
        }
        Self { models }
    }
}

fn user_models() -> Vec<ModelInfo> {
    let Some(path) = user_models_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<ModelInfo>>(&text).unwrap_or_default()
}

fn user_models_path() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("WIND_PI_HOME").or_else(|| env::var_os("PI_RUST_HOME")) {
        return Some(PathBuf::from(dir).join("models.json"));
    }
    let home = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"))?;
    let models = PathBuf::from(home).join(".wind-pi").join("models.json");
    if models.exists() {
        return Some(models);
    }
    let legacy = PathBuf::from(env::var_os("USERPROFILE").or_else(|| env::var_os("HOME"))?)
        .join(".pi-rust")
        .join("models.json");
    Some(if legacy.exists() { legacy } else { models })
}

/// Generated metadata plus a few stable IDs kept for existing configurations.
fn builtin_models() -> Vec<ModelInfo> {
    let mut models = crate::models_data::builtin();
    let curated = [
        ModelInfo::new("gpt-4o-mini", "openai", 128_000, 16_384, false, 0.15, 0.6, 0.075),
        ModelInfo::new("gpt-4o", "openai", 128_000, 16_384, false, 2.5, 10.0, 1.25),
        ModelInfo::new("gpt-4.1", "openai", 1_047_576, 32_768, false, 2.0, 8.0, 0.5),
        ModelInfo::new("gpt-4.1-mini", "openai", 1_047_576, 32_768, false, 0.4, 1.6, 0.1),
        ModelInfo::new("o3", "openai", 200_000, 100_000, true, 2.0, 8.0, 0.5),
        ModelInfo::new("o4-mini", "openai", 200_000, 100_000, true, 1.1, 4.4, 0.275),
        ModelInfo::new("deepseek-chat", "deepseek", 128_000, 8_192, false, 0.27, 1.1, 0.07),
        ModelInfo::new("deepseek-reasoner", "deepseek", 128_000, 64_000, true, 0.55, 2.19, 0.14),
        ModelInfo::new("claude-sonnet-4-5", "anthropic", 200_000, 64_000, true, 3.0, 15.0, 0.3),
        ModelInfo::new("claude-opus-4-1", "anthropic", 200_000, 32_000, true, 15.0, 75.0, 1.5),
        ModelInfo::new("gemini-2.5-pro", "google", 1_048_576, 65_536, true, 1.25, 10.0, 0.31),
        ModelInfo::new("gemini-2.5-flash", "google", 1_048_576, 65_536, true, 0.3, 2.5, 0.075),
    ];
    for model in curated {
        if !models.iter().any(|known| known.id == model.id) {
            models.push(model);
        }
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_models_by_id_or_provider_prefix() {
        let catalog = ModelCatalog::from_models(builtin_models());
        assert_eq!(catalog.context_window("deepseek-chat"), Some(128_000));
        assert_eq!(
            catalog.context_window("deepseek/deepseek-chat"),
            Some(128_000)
        );
        assert_eq!(catalog.context_window("unknown-model"), None);
    }

    #[test]
    fn computes_cost_from_pricing() {
        let model = ModelInfo::new("m", "p", 1, 1, false, 3.0, 15.0, 0.3);
        let usage = crate::ai::types::Usage {
            input: 1_000_000,
            output: 100_000,
            cache_read: 1_000_000,
            cache_write: 0,
        };
        let cost = model.cost(&usage).unwrap();
        assert!((cost - (3.0 + 1.5 + 0.3)).abs() < 1e-9);
        let unpriced = ModelInfo::new("free", "p", 1, 1, false, 0.0, 0.0, 0.0);
        assert!(unpriced.cost(&usage).is_none());
    }

    #[test]
    fn builtin_catalog_has_unique_ids() {
        let models = builtin_models();
        let mut ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), models.len());
    }
}
