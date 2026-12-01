//! OpenAI-compatible tokenizer (pure-Rust estimator).

use crate::tokenizer::{TokenCountInput, TokenCountResult, Tokenizer, TokenizerSource};
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct OpenAiTokenizer;

impl Default for OpenAiTokenizer {
    fn default() -> Self {
        Self
    }
}

impl OpenAiTokenizer {
    #[allow(dead_code)]
    fn uses_o200k(&self, model: &str) -> bool {
        let lower = model.to_lowercase();
        lower.starts_with("gpt-4o")
            || lower.starts_with("gpt-5")
            || lower.starts_with("o1")
            || lower.starts_with("o3")
            || lower.starts_with("o4")
    }

    fn estimate_text(&self, text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }

        let mut count = 0;
        let mut i = 0;
        let chars: Vec<char> = text.chars().collect();
        let len = chars.len();

        while i < len {
            let ch = chars[i];

            // CJK characters: 1 token each
            if ('\u{4e00}'..='\u{9fff}').contains(&ch)
                || ('\u{3400}'..='\u{4dbf}').contains(&ch)
                || ('\u{20000}'..='\u{2a6df}').contains(&ch)
            {
                count += 1;
                i += 1;
            }
            // ASCII word characters: accumulate into word
            else if ch.is_ascii_alphanumeric() || ch == '_' {
                let mut word_len: usize = 0;
                while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    word_len += 1;
                    i += 1;
                }
                count += word_len.div_ceil(4);
            }
            // Whitespace and punctuation: 1 token each
            else {
                count += 1;
                i += 1;
            }
        }

        count
    }
}

#[async_trait]
impl Tokenizer for OpenAiTokenizer {
    async fn count_tokens(&self, input: &TokenCountInput) -> Result<TokenCountResult, String> {
        let count = match input {
            TokenCountInput::Prompt { text, .. } => self.estimate_text(text),
            TokenCountInput::Messages { model: _, messages } => {
                let mut total = 0;
                for msg in messages {
                    let text = TokenCountInput::extract_message_text(msg);
                    total += self.estimate_text(&text);
                    total += 3; // overhead per message
                }
                total += 3; // priming tokens
                total
            }
        };

        Ok(TokenCountResult {
            count,
            source: TokenizerSource::OpenAi,
            max_model_len: None,
            cached: false,
        })
    }

    fn source(&self) -> TokenizerSource {
        TokenizerSource::OpenAi
    }
}
