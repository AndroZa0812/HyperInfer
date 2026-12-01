//! Naive tokenizer: ~4 characters per token.

use crate::tokenizer::{TokenCountInput, TokenCountResult, Tokenizer, TokenizerSource};
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct NaiveTokenizer;

impl Default for NaiveTokenizer {
    fn default() -> Self {
        Self
    }
}

#[async_trait]
impl Tokenizer for NaiveTokenizer {
    async fn count_tokens(&self, input: &TokenCountInput) -> Result<TokenCountResult, String> {
        let count = match input {
            TokenCountInput::Prompt { text, .. } => {
                if text.is_empty() {
                    0
                } else {
                    text.chars().count().div_ceil(4)
                }
            }
            TokenCountInput::Messages { messages, .. } => {
                let mut total = 0;
                for msg in messages {
                    let text = TokenCountInput::extract_message_text(msg);
                    if !text.is_empty() {
                        total += text.chars().count().div_ceil(4);
                    }
                    total += 4; // overhead per message
                }
                total
            }
        };

        Ok(TokenCountResult {
            count,
            source: TokenizerSource::Naive,
            max_model_len: None,
            cached: false,
        })
    }

    fn source(&self) -> TokenizerSource {
        TokenizerSource::Naive
    }
}
