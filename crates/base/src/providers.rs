//! Domestic (mainland China) model provider presets.
//!
//! wind-pi targets providers reachable from mainland China. Every vendor listed
//! here exposes an OpenAI-compatible `/chat/completions` endpoint, so one
//! provider implementation covers all of them; the presets only carry the
//! endpoint, the API-key variable name, and the model metadata the catalog
//! needs (context window, output limit, reasoning flag).
//!
//! This table replaces the previously generated `models_data.rs` catalog. The
//! old generator (`scripts/gen-models.mjs`) pulled foreign vendor metadata and
//! is intentionally gone: adding a vendor or model is now an edit here.
//!
//! Prices are deliberately left at 0 (unknown). Domestic vendors publish CNY
//! prices, while `ModelInfo::cost` reports USD, so a guessed conversion would
//! be worse than no estimate at all.

use crate::models::ModelInfo;

/// One model offered by a preset vendor.
pub struct ModelPreset {
    pub id: &'static str,
    pub context_window: u32,
    pub max_output: u32,
    pub reasoning: bool,
}

/// A vendor reachable from mainland China, with its OpenAI-compatible endpoint.
pub struct ProviderPreset {
    /// Stored in `settings.provider`.
    pub id: &'static str,
    /// Shown by the setup wizard and `/config`.
    pub label: &'static str,
    pub base_url: &'static str,
    /// Convenience hint only; the wizard also reads this variable's value.
    pub api_key_env: &'static str,
    /// Short note shown while picking a vendor.
    pub note: &'static str,
    /// Alternate names accepted by `--provider` and `config set provider`.
    pub aliases: &'static [&'static str],
    pub models: &'static [ModelPreset],
}

const fn model(
    id: &'static str,
    context_window: u32,
    max_output: u32,
    reasoning: bool,
) -> ModelPreset {
    ModelPreset {
        id,
        context_window,
        max_output,
        reasoning,
    }
}

/// Vendors in the order the setup wizard lists them.
pub const PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        id: "deepseek",
        label: "DeepSeek 深度求索",
        base_url: "https://api.deepseek.com/v1",
        api_key_env: "DEEPSEEK_API_KEY",
        note: "默认选择；OpenAI 兼容接口",
        aliases: &["深度求索"],
        models: &[
            model("deepseek-chat", 128_000, 8_192, false),
            model("deepseek-reasoner", 128_000, 65_536, true),
        ],
    },
    ProviderPreset {
        id: "dashscope",
        label: "阿里云百炼（通义千问 Qwen）",
        base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        api_key_env: "DASHSCOPE_API_KEY",
        note: "百炼控制台创建 API-KEY；compatible-mode 端点",
        aliases: &["qwen", "tongyi", "bailian", "通义千问"],
        models: &[
            model("qwen-max", 32_768, 8_192, false),
            model("qwen-plus", 131_072, 8_192, false),
            model("qwen-turbo", 1_000_000, 8_192, false),
            model("qwen-long", 10_000_000, 8_192, false),
        ],
    },
    ProviderPreset {
        id: "zhipu",
        label: "智谱 AI（GLM）",
        base_url: "https://open.bigmodel.cn/api/paas/v4",
        api_key_env: "ZHIPUAI_API_KEY",
        note: "open.bigmodel.cn 的 v4 端点",
        aliases: &["glm", "bigmodel", "智谱"],
        models: &[
            model("glm-4.6", 200_000, 131_072, true),
            model("glm-4.5", 131_072, 98_304, true),
            model("glm-4-plus", 131_072, 4_096, false),
            model("glm-4-flash", 131_072, 4_096, false),
        ],
    },
    ProviderPreset {
        id: "moonshot",
        label: "月之暗面 Kimi（Moonshot）",
        base_url: "https://api.moonshot.cn/v1",
        api_key_env: "MOONSHOT_API_KEY",
        note: "moonshot.cn 开放平台",
        aliases: &["kimi", "月之暗面"],
        models: &[
            model("kimi-k2-0905-preview", 262_144, 16_384, false),
            model("moonshot-v1-128k", 131_072, 8_192, false),
            model("moonshot-v1-32k", 32_768, 8_192, false),
            model("moonshot-v1-8k", 8_192, 8_192, false),
        ],
    },
    ProviderPreset {
        id: "volcengine",
        label: "火山方舟（豆包 Doubao）",
        base_url: "https://ark.cn-beijing.volces.com/api/v3",
        api_key_env: "ARK_API_KEY",
        note: "也可把 model 填成推理接入点 ID（ep-...）",
        aliases: &["ark", "doubao", "豆包", "火山"],
        models: &[
            model("doubao-seed-1-6-250615", 262_144, 32_768, true),
            model("doubao-seed-1-6-flash-250615", 262_144, 32_768, true),
            model("doubao-1-5-pro-32k-250115", 32_768, 12_288, false),
        ],
    },
    ProviderPreset {
        id: "hunyuan",
        label: "腾讯混元（Hunyuan）",
        base_url: "https://api.hunyuan.cloud.tencent.com/v1",
        api_key_env: "HUNYUAN_API_KEY",
        note: "腾讯云控制台创建 API Key",
        aliases: &["tencent", "混元"],
        models: &[
            model("hunyuan-turbos-latest", 32_768, 8_192, false),
            model("hunyuan-large-latest", 32_768, 8_192, false),
            model("hunyuan-t1-latest", 32_768, 16_384, true),
        ],
    },
    ProviderPreset {
        id: "qianfan",
        label: "百度千帆（文心 ERNIE）",
        base_url: "https://qianfan.baidubce.com/v2",
        api_key_env: "QIANFAN_API_KEY",
        note: "千帆 v2 OpenAI 兼容端点",
        aliases: &["ernie", "baidu", "文心", "千帆"],
        models: &[
            model("ernie-4.5-turbo-128k", 131_072, 8_192, false),
            model("ernie-x1-turbo-32k", 32_768, 8_192, true),
            model("ernie-4.0-8k", 8_192, 2_048, false),
        ],
    },
    ProviderPreset {
        id: "spark",
        label: "讯飞星火（Spark）",
        base_url: "https://spark-api-open.xf-yun.com/v1",
        api_key_env: "SPARK_API_KEY",
        note: "星火 OpenAI 兼容端点（APIKey:APISecret 形式的 http 鉴权）",
        aliases: &["xfyun", "iflytek", "星火"],
        models: &[
            model("4.0Ultra", 8_192, 8_192, false),
            model("max-32k", 32_768, 8_192, false),
            model("generalv3.5", 8_192, 8_192, false),
            model("lite", 8_192, 8_192, false),
        ],
    },
    ProviderPreset {
        id: "siliconflow",
        label: "硅基流动（SiliconFlow）",
        base_url: "https://api.siliconflow.cn/v1",
        api_key_env: "SILICONFLOW_API_KEY",
        note: "聚合多家开源模型；模型 ID 带 vendor/ 前缀",
        aliases: &["sf", "硅基"],
        models: &[
            model("deepseek-ai/DeepSeek-V3", 131_072, 8_192, false),
            model("deepseek-ai/DeepSeek-R1", 131_072, 65_536, true),
            model("Qwen/Qwen3-235B-A22B", 131_072, 16_384, true),
            model("moonshotai/Kimi-K2-Instruct", 262_144, 16_384, false),
        ],
    },
    ProviderPreset {
        id: "minimax",
        label: "MiniMax",
        base_url: "https://api.minimax.chat/v1",
        api_key_env: "MINIMAX_API_KEY",
        note: "MiniMax 开放平台",
        aliases: &["abab"],
        models: &[
            model("MiniMax-Text-01", 1_000_000, 8_192, false),
            model("abab6.5s-chat", 245_760, 8_192, false),
        ],
    },
    ProviderPreset {
        id: "stepfun",
        label: "阶跃星辰（StepFun）",
        base_url: "https://api.stepfun.com/v1",
        api_key_env: "STEPFUN_API_KEY",
        note: "阶跃星辰开放平台",
        aliases: &["step", "阶跃"],
        models: &[
            model("step-2-16k", 16_384, 4_096, false),
            model("step-1-8k", 8_192, 4_096, false),
        ],
    },
];

/// Every preset, in wizard order.
pub fn all() -> &'static [ProviderPreset] {
    PRESETS
}

/// Resolves a vendor by id or alias, case-insensitively.
pub fn find(id: &str) -> Option<&'static ProviderPreset> {
    let needle = id.trim();
    if needle.is_empty() {
        return None;
    }
    PRESETS.iter().find(|preset| {
        preset.id.eq_ignore_ascii_case(needle)
            || preset
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(needle))
    })
}

/// The vendor whose base URL (or model list) matches a configured endpoint.
pub fn for_base_url(base_url: &str) -> Option<&'static ProviderPreset> {
    let needle = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    PRESETS.iter().find(|preset| {
        let base = preset.base_url.trim_end_matches('/').to_ascii_lowercase();
        needle == base || needle.starts_with(&base)
    })
}

/// The vendor that offers `model`, if any.
pub fn for_model(model: &str) -> Option<&'static ProviderPreset> {
    let needle = model.trim();
    PRESETS.iter().find(|preset| {
        preset
            .models
            .iter()
            .any(|candidate| candidate.id.eq_ignore_ascii_case(needle))
    })
}

/// The default vendor.
pub fn default_preset() -> &'static ProviderPreset {
    &PRESETS[0]
}

/// The default model of a vendor.
pub fn default_model(preset: &ProviderPreset) -> &'static str {
    preset.models.first().map_or("", |model| model.id)
}

/// The built-in model catalog: every preset model tagged with its vendor.
pub fn catalog() -> Vec<ModelInfo> {
    let mut models = Vec::new();
    for preset in PRESETS {
        for model in preset.models {
            models.push(ModelInfo::new(
                model.id,
                preset.id,
                model.context_window,
                model.max_output,
                model.reasoning,
                0.0,
                0.0,
                0.0,
            ));
        }
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_is_openai_compatible_and_has_models() {
        for preset in all() {
            assert!(!preset.models.is_empty(), "{} has no models", preset.id);
            assert!(
                preset.base_url.starts_with("https://"),
                "{} needs an https endpoint",
                preset.id
            );
            assert!(
                preset.api_key_env.ends_with("_API_KEY"),
                "{} needs an env hint",
                preset.id
            );
        }
    }

    #[test]
    fn presets_and_models_have_unique_ids() {
        let mut ids: Vec<&str> = all().iter().map(|preset| preset.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all().len());

        let mut model_ids: Vec<String> = catalog().into_iter().map(|model| model.id).collect();
        model_ids.sort_unstable();
        model_ids.dedup();
        assert_eq!(model_ids.len(), catalog().len());
    }

    #[test]
    fn resolves_ids_aliases_and_endpoints() {
        assert_eq!(find("DeepSeek").unwrap().id, "deepseek");
        assert_eq!(find("qwen").unwrap().id, "dashscope");
        assert_eq!(find("kimi").unwrap().id, "moonshot");
        assert!(find("nope").is_none());
        assert_eq!(
            for_base_url("https://api.deepseek.com/v1/").unwrap().id,
            "deepseek"
        );
        assert_eq!(for_model("glm-4.6").unwrap().id, "zhipu");
    }

    #[test]
    fn catalog_marks_slash_model_ids() {
        let catalog = catalog();
        let kimi = catalog
            .iter()
            .find(|model| model.id == "deepseek-ai/DeepSeek-R1")
            .unwrap();
        assert_eq!(kimi.provider, "siliconflow");
        assert_eq!(kimi.context_window, 131_072);
    }
}
