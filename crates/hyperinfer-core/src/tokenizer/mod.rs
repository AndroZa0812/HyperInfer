//! Tokenizer abstraction for LLM token counting.

mod fallback;
mod naive;
mod openai;
mod provider;

pub use fallback::FallbackTokenizer;
pub use naive::NaiveTokenizer;
pub use openai::OpenAiTokenizer;
pub use provider::ProviderTokenizer;

use crate::types::ChatMessage;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TokenizerSource {
    Provider,
    #[default]
    OpenAi,
    Naive,
}

impl TokenizerSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            TokenizerSource::Provider => "provider",
            TokenizerSource::OpenAi => "openai",
            TokenizerSource::Naive => "naive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TokenizerProtocol {
    #[default]
    Auto,
    Vllm,
    LlamaCpp,
    Anthropic,
    Gemini,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenizerConfig {
    #[serde(default)]
    pub kind: TokenizerSource,
    pub endpoint: Option<String>,
    #[serde(default)]
    pub protocol: TokenizerProtocol,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub enabled: bool,
}

fn default_timeout_ms() -> u64 {
    1500
}

impl Default for TokenizerConfig {
    fn default() -> Self {
        Self {
            kind: TokenizerSource::OpenAi,
            endpoint: None,
            protocol: TokenizerProtocol::Auto,
            timeout_ms: 1500,
            enabled: false,
        }
    }
}

impl TokenizerConfig {
    pub fn from_metadata(metadata: Option<&serde_json::Value>) -> Self {
        let tokenizer = match metadata {
            Some(m) => m.get("tokenizer"),
            None => None,
        };

        match tokenizer {
            Some(obj) if obj.is_object() => {
                let kind = match obj.get("kind") {
                    Some(k) if k.is_string() => match k.as_str() {
                        Some("provider") => TokenizerSource::Provider,
                        Some("naive") => TokenizerSource::Naive,
                        _ => TokenizerSource::OpenAi,
                    },
                    _ => TokenizerSource::OpenAi,
                };

                let endpoint = obj
                    .get("endpoint")
                    .and_then(|e| e.as_str())
                    .map(|s| s.to_string());

                let protocol = match obj.get("protocol") {
                    Some(p) if p.is_string() => match p.as_str() {
                        Some("vllm") => TokenizerProtocol::Vllm,
                        Some("llama_cpp") => TokenizerProtocol::LlamaCpp,
                        Some("anthropic") => TokenizerProtocol::Anthropic,
                        Some("gemini") => TokenizerProtocol::Gemini,
                        _ => TokenizerProtocol::Auto,
                    },
                    _ => TokenizerProtocol::Auto,
                };

                let timeout_ms = obj
                    .get("timeout_ms")
                    .and_then(|t| t.as_u64())
                    .unwrap_or(1500);

                let enabled = obj
                    .get("enabled")
                    .and_then(|e| e.as_bool())
                    .unwrap_or(false);

                Self {
                    kind,
                    endpoint,
                    protocol,
                    timeout_ms,
                    enabled,
                }
            }
            _ => Self::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum TokenCountInput {
    Prompt {
        model: String,
        text: String,
    },
    Messages {
        model: String,
        messages: Vec<ChatMessage>,
    },
}

impl TokenCountInput {
    pub(crate) fn extract_message_text(msg: &ChatMessage) -> String {
        if let Some(parts) = &msg.content_parts {
            let mut texts = Vec::new();
            for part in parts {
                match part {
                    crate::types::ContentPart::Text { text } => {
                        texts.push(text.clone());
                    }
                    crate::types::ContentPart::ImageUrl { .. } => {
                        texts.push("[image]".to_string());
                    }
                }
            }
            texts.join(" ")
        } else {
            msg.content.clone()
        }
    }
}

#[derive(Debug, Clone)]
pub struct TokenCountResult {
    pub count: usize,
    pub source: TokenizerSource,
    pub max_model_len: Option<usize>,
    pub cached: bool,
}

#[async_trait]
pub trait Tokenizer: Send + Sync {
    async fn count_tokens(&self, input: &TokenCountInput) -> Result<TokenCountResult, String>;
    fn source(&self) -> TokenizerSource;
}

#[cfg(test)]
mod tests;
