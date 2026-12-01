//! Fallback tokenizer with caching and multi-source support.

use crate::tokenizer::{
    NaiveTokenizer, OpenAiTokenizer, ProviderTokenizer, TokenCountInput, TokenCountResult,
    Tokenizer, TokenizerConfig, TokenizerSource,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

pub struct FallbackTokenizer {
    config: TokenizerConfig,
    provider: Option<ProviderTokenizer>,
    openai: OpenAiTokenizer,
    naive: NaiveTokenizer,
    cache: Arc<RwLock<HashMap<String, (TokenCountResult, Instant)>>>,
}

impl FallbackTokenizer {
    pub fn new(config: TokenizerConfig, provider: Option<ProviderTokenizer>) -> Self {
        Self {
            config,
            provider,
            openai: OpenAiTokenizer,
            naive: NaiveTokenizer,
            cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn cache_key(&self, input: &TokenCountInput) -> String {
        let key_str = match input {
            TokenCountInput::Prompt { model, text } => {
                format!("prompt:{}:{}", model, text)
            }
            TokenCountInput::Messages { model, messages } => {
                let pairs: Vec<serde_json::Value> = messages
                    .iter()
                    .map(|msg| {
                        let role = match msg.role {
                            crate::types::MessageRole::System => "system",
                            crate::types::MessageRole::User => "user",
                            crate::types::MessageRole::Assistant => "assistant",
                            crate::types::MessageRole::Tool => "tool",
                        };
                        serde_json::json!({
                            "role": role,
                            "content": TokenCountInput::extract_message_text(msg)
                        })
                    })
                    .collect();
                let serialized = serde_json::to_string(&pairs).unwrap_or_default();
                format!("messages:{}:{}", model, serialized)
            }
        };
        crate::hash_key(&key_str)
    }

    async fn get_cached(&self, key: &str) -> Option<TokenCountResult> {
        let cache = self.cache.read().await;
        if let Some((result, time)) = cache.get(key) {
            if time.elapsed().as_secs() < 60 {
                let mut cached_result = result.clone();
                cached_result.cached = true;
                return Some(cached_result);
            }
        }
        None
    }

    async fn set_cached(&self, key: String, result: TokenCountResult) {
        let mut cache = self.cache.write().await;
        if cache.len() >= 1024 {
            let keys: Vec<String> = cache.keys().cloned().collect();
            if let Some(oldest_key) = keys.first() {
                cache.remove(oldest_key);
            }
        }
        cache.insert(key, (result, Instant::now()));
    }

    pub async fn count_tokens(&self, input: &TokenCountInput) -> TokenCountResult {
        let key = self.cache_key(input);

        if let Some(cached) = self.get_cached(&key).await {
            tracing::debug!(
                source = cached.source.as_str(),
                count = cached.count,
                cached = true,
                "Computed token count"
            );
            return cached;
        }

        let result = match self.config.kind {
            TokenizerSource::Provider => {
                if self.config.enabled {
                    match self.provider.as_ref() {
                        Some(provider) => match provider.count_tokens(input).await {
                            Ok(r) => r,
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    "Provider tokenizer failed, falling back to OpenAI"
                                );
                                match self.openai.count_tokens(input).await {
                                    Ok(r) => r,
                                    Err(e2) => {
                                        tracing::warn!(
                                            error = %e2,
                                            "OpenAI tokenizer failed, falling back to naive"
                                        );
                                        self.naive.count_tokens(input).await.unwrap_or(
                                            TokenCountResult {
                                                count: 0,
                                                source: TokenizerSource::Naive,
                                                max_model_len: None,
                                                cached: false,
                                            },
                                        )
                                    }
                                }
                            }
                        },
                        None => match self.openai.count_tokens(input).await {
                            Ok(r) => r,
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    "OpenAI tokenizer failed, falling back to naive"
                                );
                                self.naive
                                    .count_tokens(input)
                                    .await
                                    .unwrap_or(TokenCountResult {
                                        count: 0,
                                        source: TokenizerSource::Naive,
                                        max_model_len: None,
                                        cached: false,
                                    })
                            }
                        },
                    }
                } else {
                    match self.openai.count_tokens(input).await {
                        Ok(r) => r,
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "OpenAI tokenizer failed, falling back to naive"
                            );
                            self.naive
                                .count_tokens(input)
                                .await
                                .unwrap_or(TokenCountResult {
                                    count: 0,
                                    source: TokenizerSource::Naive,
                                    max_model_len: None,
                                    cached: false,
                                })
                        }
                    }
                }
            }
            TokenizerSource::OpenAi => match self.openai.count_tokens(input).await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "OpenAI tokenizer failed, falling back to naive"
                    );
                    self.naive
                        .count_tokens(input)
                        .await
                        .unwrap_or(TokenCountResult {
                            count: 0,
                            source: TokenizerSource::Naive,
                            max_model_len: None,
                            cached: false,
                        })
                }
            },
            TokenizerSource::Naive => {
                self.naive
                    .count_tokens(input)
                    .await
                    .unwrap_or(TokenCountResult {
                        count: 0,
                        source: TokenizerSource::Naive,
                        max_model_len: None,
                        cached: false,
                    })
            }
        };

        let result_to_cache = result.clone();
        self.set_cached(key, result_to_cache).await;

        tracing::debug!(
            source = result.source.as_str(),
            count = result.count,
            cached = false,
            "Computed token count"
        );

        result
    }
}
