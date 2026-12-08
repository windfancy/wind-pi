//! AI layer: message types, provider abstraction, and streaming requests.

pub mod anthropic;
pub mod bedrock;
pub use crate::event;
pub mod google;
pub mod openai;
pub use crate::pull;
pub mod retry;
pub mod sse;
pub use crate::types;

use std::future::Future;
use std::pin::Pin;

use anyhow::Result;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::ai::event::AssistantEvent;
use crate::ai::types::Model;

pub use crate::provider::{ChatRequest, Provider};

/// The provider selected for this run.
pub enum AnyProvider {
    OpenAi(openai::OpenAiProvider),
    Anthropic(anthropic::AnthropicProvider),
    Google(google::GoogleProvider),
    Bedrock(bedrock::BedrockProvider),
}

impl AnyProvider {
    /// Installs the credential refresher on every backend that authenticates
    /// with an API key.
    ///
    /// Bedrock signs requests with AWS credentials, not with `api_key`, so a
    /// token helper has nothing to refresh there.
    pub fn with_refresh(self, refresh: Option<crate::credentials::SharedKey>) -> Self {
        match self {
            Self::OpenAi(provider) => Self::OpenAi(provider.with_refresh(refresh)),
            Self::Anthropic(provider) => Self::Anthropic(provider.with_refresh(refresh)),
            Self::Google(provider) => Self::Google(provider.with_refresh(refresh)),
            bedrock @ Self::Bedrock(_) => bedrock,
        }
    }

    /// Picks a provider from the explicit setting, or infers it from the base
    /// URL and model name (`auto`).
    pub fn for_model(provider: Option<&str>, base_url: &str, model: &str) -> Result<Self> {
        enum Kind {
            OpenAi,
            Anthropic,
            Google,
            Bedrock,
        }
        let explicit = provider.unwrap_or("auto").trim().to_ascii_lowercase();
        let kind = match explicit.as_str() {
            "anthropic" | "anthropic-messages" => Kind::Anthropic,
            "google" | "google-generative-ai" => Kind::Google,
            "bedrock" | "bedrock-converse-stream" => Kind::Bedrock,
            "openai" | "openai-completions" | "openai-compatible" => Kind::OpenAi,
            // Every domestic preset (DeepSeek, DashScope, GLM, Moonshot, Ark,
            // Hunyuan, Qianfan, Spark, SiliconFlow, MiniMax, StepFun) speaks the
            // OpenAI-compatible chat API, so the vendor id only picks metadata.
            name if crate::providers::find(name).is_some() => Kind::OpenAi,
            _ => {
                let base = base_url.to_ascii_lowercase();
                let model = model.to_ascii_lowercase();
                if base.contains("anthropic") || model.starts_with("claude") {
                    Kind::Anthropic
                } else if base.contains("generativelanguage")
                    || base.contains("googleapis")
                    || model.starts_with("gemini")
                {
                    Kind::Google
                } else if base.contains("bedrock-runtime")
                    || model.starts_with("anthropic.claude")
                    || model.starts_with("amazon.")
                    || model.starts_with("meta.llama")
                    || model.starts_with("mistral.")
                {
                    Kind::Bedrock
                } else {
                    Kind::OpenAi
                }
            }
        };
        Ok(match kind {
            Kind::OpenAi => Self::OpenAi(openai::OpenAiProvider::new()?),
            Kind::Anthropic => Self::Anthropic(anthropic::AnthropicProvider::new()?),
            Kind::Google => Self::Google(google::GoogleProvider::new()?),
            Kind::Bedrock => Self::Bedrock(bedrock::BedrockProvider::new(base_url)?),
        })
    }
}

impl Provider for AnyProvider {
    fn name(&self) -> &'static str {
        match self {
            AnyProvider::OpenAi(provider) => provider.name(),
            AnyProvider::Anthropic(provider) => provider.name(),
            AnyProvider::Google(provider) => provider.name(),
            AnyProvider::Bedrock(provider) => provider.name(),
        }
    }

    fn stream(
        &self,
        model: &Model,
        request: ChatRequest<'_>,
    ) -> impl Future<Output = Result<UnboundedReceiver<AssistantEvent>>> + Send + 'static {
        let future: Pin<
            Box<dyn Future<Output = Result<UnboundedReceiver<AssistantEvent>>> + Send + 'static>,
        > = match self {
            AnyProvider::OpenAi(provider) => Box::pin(provider.stream(model, request)),
            AnyProvider::Anthropic(provider) => Box::pin(provider.stream(model, request)),
            AnyProvider::Google(provider) => Box::pin(provider.stream(model, request)),
            AnyProvider::Bedrock(provider) => Box::pin(provider.stream(model, request)),
        };
        future
    }
}
