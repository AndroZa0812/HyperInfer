//! Provider tokenizer that calls external tokenizer endpoints.

use crate::tokenizer::{
    TokenCountInput, TokenCountResult, Tokenizer, TokenizerProtocol, TokenizerSource,
};
use async_trait::async_trait;
use std::time::Duration;

mod anthropic;
mod gemini;
mod llamacpp;
mod vllm;

use anthropic::tokenize_anthropic;
use gemini::tokenize_gemini;
use llamacpp::tokenize_llamacpp;
use vllm::tokenize_vllm;

pub struct ProviderTokenizer {
    endpoint: String,
    protocol: TokenizerProtocol,
    api_key: Option<String>,
    #[allow(dead_code)]
    timeout: Duration,
    client: reqwest::Client,
}

impl ProviderTokenizer {
    pub fn new(
        endpoint: String,
        protocol: TokenizerProtocol,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .expect("Failed to build reqwest client");
        Self::with_client(client, endpoint, protocol, api_key, timeout)
    }

    pub fn with_client(
        client: reqwest::Client,
        endpoint: String,
        protocol: TokenizerProtocol,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            endpoint,
            protocol,
            api_key,
            timeout,
            client,
        }
    }

    pub fn resolve_tokenize_url(
        base_url: &str,
        protocol: TokenizerProtocol,
        model: &str,
    ) -> String {
        let base = base_url.trim_end_matches('/');

        match protocol {
            TokenizerProtocol::Vllm | TokenizerProtocol::LlamaCpp | TokenizerProtocol::Auto => {
                let base = if let Some(stripped) = base.strip_suffix("/v1") {
                    stripped.to_string()
                } else {
                    base.to_string()
                };
                if base.ends_with("/tokenize") {
                    base
                } else {
                    format!("{}/tokenize", base)
                }
            }
            TokenizerProtocol::Anthropic => {
                let base = if base.ends_with("/v1") {
                    base.to_string()
                } else {
                    format!("{}/v1", base)
                };
                format!("{}/messages/count_tokens", base)
            }
            TokenizerProtocol::Gemini => {
                let base = if base.ends_with("/v1beta") {
                    base.to_string()
                } else {
                    format!("{}/v1beta", base)
                };
                format!("{}/models/{}:countTokens", base, model)
            }
        }
    }
}

#[async_trait]
impl Tokenizer for ProviderTokenizer {
    async fn count_tokens(&self, input: &TokenCountInput) -> Result<TokenCountResult, String> {
        match &self.protocol {
            TokenizerProtocol::Vllm => {
                tokenize_vllm(&self.client, &self.endpoint, &self.api_key, input).await
            }
            TokenizerProtocol::LlamaCpp => {
                tokenize_llamacpp(&self.client, &self.endpoint, &self.api_key, input).await
            }
            TokenizerProtocol::Anthropic => {
                tokenize_anthropic(&self.client, &self.endpoint, &self.api_key, input).await
            }
            TokenizerProtocol::Gemini => {
                tokenize_gemini(&self.client, &self.endpoint, &self.api_key, input).await
            }
            TokenizerProtocol::Auto => {
                match tokenize_vllm(&self.client, &self.endpoint, &self.api_key, input).await {
                    Ok(r) => Ok(r),
                    Err(e) if e.contains("HTTP 400") || e.contains("HTTP 422") => {
                        tokenize_llamacpp(&self.client, &self.endpoint, &self.api_key, input).await
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }

    fn source(&self) -> TokenizerSource {
        TokenizerSource::Provider
    }
}
