//! Built-in model metadata and user overrides.
//!
//! The catalog supplies context windows for compaction and lets `/models`
//! list what is known. Unknown model IDs fall back to defaults.

use std::collections::HashMap;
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
    /// Extended-thinking budget per level (`low` → 2048, `high` → 16384, ...).
    /// Empty uses the built-in table, which is tuned for the vendors this
    /// program ships with; a model that accepts a wider budget can raise it in
    /// `models.json` without a rebuild.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_budgets: Option<HashMap<String, u32>>,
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
            thinking_budgets: None,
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

    /// Looks up a model by exact ID, then by the last segment of a
    /// `vendor/model` or `provider/model` reference. The exact match runs first
    /// so aggregated catalogs (`deepseek-ai/DeepSeek-R1`) stay addressable.
    pub fn find(&self, id: &str) -> Option<&ModelInfo> {
        if let Some(model) = self
            .models
            .iter()
            .find(|model| model.id.eq_ignore_ascii_case(id))
        {
            return Some(model);
        }
        let tail = id.rsplit('/').next().unwrap_or(id);
        if tail.eq_ignore_ascii_case(id) {
            return None;
        }
        self.models
            .iter()
            .find(|model| model.id.eq_ignore_ascii_case(tail))
    }

    pub fn context_window(&self, id: &str) -> Option<u32> {
        self.find(id).map(|model| model.context_window)
    }

    /// Per-model thinking budget from the catalog, if one is configured.
    ///
    /// Only the override lives here: each provider keeps its own defaults,
    /// because the same level means different token counts on different wires.
    pub fn thinking_budget_override(&self, model_id: &str, level: &str) -> Option<u32> {
        let level = level.trim().to_ascii_lowercase();
        self.find(model_id)
            .and_then(|model| model.thinking_budgets.as_ref())
            .and_then(|overrides| overrides.get(&level).copied())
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

/// `models.json` lives beside the config file, so the executable directory
/// (release layout) and `WIND_PI_HOME` both work without a second rule.
fn user_models_path() -> Option<PathBuf> {
    let config = crate::settings::Settings::default_path();
    let dir = config.parent()?;
    let models = dir.join("models.json");
    Some(models)
}

/// Built-in metadata: the domestic provider presets in `providers`.
fn builtin_models() -> Vec<ModelInfo> {
    crate::providers::catalog()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinking_budgets_come_from_the_catalog_when_configured() {
        let mut model = ModelInfo::new("tuned", "p", 1, 1, true, 0.0, 0.0, 0.0);
        let catalog = ModelCatalog::from_models(vec![model.clone()]);
        assert_eq!(
            catalog.thinking_budget_override("tuned", "high"),
            None,
            "no override means the provider's own table applies"
        );
        model.thinking_budgets = Some(HashMap::from([("high".to_string(), 16_384u32)]));
        let catalog = ModelCatalog::from_models(vec![model]);
        assert_eq!(
            catalog.thinking_budget_override("tuned", "high"),
            Some(16_384)
        );
        // Level names are case-insensitive, and unlisted levels stay unset.
        assert_eq!(
            catalog.thinking_budget_override("tuned", "HIGH"),
            Some(16_384)
        );
        assert_eq!(catalog.thinking_budget_override("tuned", "low"), None);
    }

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
