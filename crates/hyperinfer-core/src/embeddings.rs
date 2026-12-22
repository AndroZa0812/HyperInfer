//! OpenAI-compatible embedding request/response types.

use serde::{Deserialize, Serialize};

use crate::error::HyperInferError;
use crate::tokenizer::{OpenAiTokenizer, TokenCountInput, Tokenizer};
use crate::types::Usage;

/// Input for an embedding request. Can be a single string or an array of strings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum EmbeddingInput {
    Single(String),
    Multiple(Vec<String>),
}

impl Default for EmbeddingInput {
    fn default() -> Self {
        EmbeddingInput::Single(String::new())
    }
}

impl EmbeddingInput {
    /// Returns the input as a slice of string references.
    pub fn texts(&self) -> Vec<&str> {
        match self {
            EmbeddingInput::Single(s) => vec![s.as_str()],
            EmbeddingInput::Multiple(v) => v.iter().map(|s| s.as_str()).collect(),
        }
    }

    /// Consumes the input and returns owned strings.
    pub fn into_texts(self) -> Vec<String> {
        match self {
            EmbeddingInput::Single(s) => vec![s],
            EmbeddingInput::Multiple(v) => v,
        }
    }

    /// Returns true if there are no input strings.
    pub fn is_empty(&self) -> bool {
        match self {
            EmbeddingInput::Single(s) => s.is_empty(),
            EmbeddingInput::Multiple(v) => v.is_empty(),
        }
    }

    /// Rough token estimate: sum of text lengths / 4, minimum 1.
    pub fn estimated_tokens(&self) -> u64 {
        let total_chars: usize = self.texts().iter().map(|s| s.len()).sum();
        ((total_chars as u64) / 4).max(1)
    }
}

/// Encoding format for the embedding output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum EncodingFormat {
    #[default]
    Float,
    Base64,
}

/// Request body for POST /v1/embeddings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EmbeddingRequest {
    pub model: String,
    pub input: EmbeddingInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding_format: Option<EncodingFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Gateway-enforced truncation applied before dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation: Option<Truncation>,
    /// Best-effort vendor-specific parameters merged into the upstream body.
    /// Not validated and carries no compatibility promise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "openapi",
        schema(value_type = Option<std::collections::HashMap<String, serde_json::Value>>)
    )]
    pub provider_options: Option<serde_json::Map<String, serde_json::Value>>,
}

/// How the gateway truncates an input that exceeds the token budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TruncationMode {
    /// Fail when the input exceeds `max_tokens`.
    Error,
    /// Keep the beginning, drop the end.
    #[default]
    End,
    /// Keep the end, drop the beginning.
    Start,
}

/// Gateway-enforced truncation settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Truncation {
    #[serde(default)]
    pub mode: TruncationMode,
    /// Maximum tokens to keep per input; must be greater than 0.
    pub max_tokens: u32,
}

/// Provider option keys the gateway owns and never forwards.
pub const RESERVED_PROVIDER_OPTIONS: &[&str] = &[
    "model",
    "input",
    "dimensions",
    "encoding_format",
    "truncation",
    "user",
];

/// Summary of a gateway truncation pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TruncationStats {
    pub truncated_inputs: usize,
    pub original_tokens: usize,
    pub kept_tokens: usize,
}

impl EmbeddingRequest {
    /// Validates the request, returning an error if invalid.
    pub fn validate(&self) -> Result<(), HyperInferError> {
        if self.model.is_empty() {
            return Err(HyperInferError::Config(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "model must not be empty",
            )));
        }
        if self.input.is_empty() {
            return Err(HyperInferError::Config(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "input must not be empty",
            )));
        }
        for text in self.input.texts() {
            if text.is_empty() {
                return Err(HyperInferError::Config(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "each input string must not be empty",
                )));
            }
        }
        if let Some(dims) = self.dimensions {
            if dims == 0 {
                return Err(HyperInferError::Config(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "dimensions must be greater than 0",
                )));
            }
        }
        if let Some(truncation) = self.truncation {
            if truncation.max_tokens == 0 {
                return Err(HyperInferError::Config(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "truncation.max_tokens must be greater than 0",
                )));
            }
        }
        if let Some(options) = &self.provider_options {
            for key in options.keys() {
                if RESERVED_PROVIDER_OPTIONS.contains(&key.as_str()) {
                    return Err(HyperInferError::Config(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("provider_options key '{key}' is reserved"),
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Truncate the input using HyperInfer's local tokenizer.
///
/// The guarantee is "at most `max_tokens` tokens as measured by the local
/// tokenizer", not the upstream model's exact tokenization.
pub async fn truncate_input(
    input: &mut EmbeddingInput,
    truncation: Truncation,
    model: &str,
) -> Result<TruncationStats, HyperInferError> {
    truncate_input_with(input, truncation, model, &OpenAiTokenizer).await
}

/// Truncate the input using the supplied tokenizer.
pub async fn truncate_input_with(
    input: &mut EmbeddingInput,
    truncation: Truncation,
    model: &str,
    tokenizer: &dyn Tokenizer,
) -> Result<TruncationStats, HyperInferError> {
    if truncation.max_tokens == 0 {
        return Err(invalid_input(
            "truncation.max_tokens must be greater than 0",
        ));
    }

    let mut stats = TruncationStats::default();
    match input {
        EmbeddingInput::Single(text) => {
            truncate_one(tokenizer, model, text, 0, truncation, &mut stats).await?;
        }
        EmbeddingInput::Multiple(texts) => {
            for (index, text) in texts.iter_mut().enumerate() {
                truncate_one(tokenizer, model, text, index, truncation, &mut stats).await?;
            }
        }
    }
    Ok(stats)
}

fn invalid_input(message: impl Into<String>) -> HyperInferError {
    HyperInferError::Config(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        message.into(),
    ))
}

async fn count_text(
    tokenizer: &dyn Tokenizer,
    model: &str,
    text: &str,
) -> Result<usize, HyperInferError> {
    tokenizer
        .count_tokens(&TokenCountInput::Prompt {
            model: model.to_string(),
            text: text.to_string(),
        })
        .await
        .map(|r| r.count)
        .map_err(|e| {
            HyperInferError::Config(std::io::Error::other(format!("tokenizer error: {e}")))
        })
}

async fn truncate_one(
    tokenizer: &dyn Tokenizer,
    model: &str,
    text: &mut String,
    index: usize,
    truncation: Truncation,
    stats: &mut TruncationStats,
) -> Result<(), HyperInferError> {
    let original = count_text(tokenizer, model, text).await?;
    stats.original_tokens += original;

    let max = truncation.max_tokens as usize;
    if original <= max {
        stats.kept_tokens += original;
        return Ok(());
    }

    if truncation.mode == TruncationMode::Error {
        return Err(invalid_input(format!(
            "input[{index}] has {original} tokens, exceeding max_tokens {max}"
        )));
    }

    let offsets: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();

    let cut = match truncation.mode {
        TruncationMode::End => {
            // Largest prefix under the budget.
            let (mut lo, mut hi, mut best) = (0usize, offsets.len() - 1, 0usize);
            while lo <= hi {
                let mid = (lo + hi) / 2;
                if count_text(tokenizer, model, &text[..offsets[mid]]).await? <= max {
                    best = mid;
                    lo = mid + 1;
                } else if mid == 0 {
                    break;
                } else {
                    hi = mid - 1;
                }
            }
            offsets[best]
        }
        TruncationMode::Start => {
            // Smallest suffix start under the budget.
            let last = offsets.len() - 1;
            let (mut lo, mut hi, mut best) = (0usize, last, last);
            while lo <= hi {
                let mid = (lo + hi) / 2;
                if count_text(tokenizer, model, &text[offsets[mid]..]).await? <= max {
                    best = mid;
                    if mid == 0 {
                        break;
                    }
                    hi = mid - 1;
                } else {
                    lo = mid + 1;
                }
            }
            offsets[best]
        }
        TruncationMode::Error => unreachable!("handled above"),
    };

    let truncated: String = match truncation.mode {
        TruncationMode::End => text[..cut].to_string(),
        _ => text[cut..].to_string(),
    };
    if truncated.is_empty() {
        return Err(invalid_input(format!(
            "max_tokens {max} is too small for input[{index}]"
        )));
    }

    let kept = count_text(tokenizer, model, &truncated).await?;
    *text = truncated;
    stats.kept_tokens += kept;
    stats.truncated_inputs += 1;
    Ok(())
}

/// A single embedding result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EmbeddingData {
    pub index: u32,
    pub embedding: Vec<f32>,
    #[serde(default = "embedding_object")]
    pub object: String,
}

fn embedding_object() -> String {
    "embedding".to_string()
}

/// Usage information for an embedding request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EmbeddingUsage {
    #[serde(default)]
    pub prompt_tokens: u32,
    #[serde(default)]
    pub total_tokens: u32,
}

/// Response body for POST /v1/embeddings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EmbeddingResponse {
    #[serde(default)]
    pub id: String,
    #[serde(default = "list_object")]
    pub object: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub data: Vec<EmbeddingData>,
    #[serde(default)]
    pub usage: EmbeddingUsage,
}

fn list_object() -> String {
    "list".to_string()
}

impl EmbeddingResponse {
    /// Converts to the shared Usage type for logging.
    pub fn to_usage(&self) -> Usage {
        Usage {
            input_tokens: self.usage.prompt_tokens,
            output_tokens: 0,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_input_single_string() {
        let input: EmbeddingInput = serde_json::from_str(r#""hello""#).unwrap();
        assert_eq!(input.texts(), vec!["hello"]);
        assert!(!input.is_empty());
    }

    #[test]
    fn test_input_array() {
        let input: EmbeddingInput = serde_json::from_str(r#"["a", "b"]"#).unwrap();
        assert_eq!(input.texts(), vec!["a", "b"]);
        assert!(!input.is_empty());
    }

    #[test]
    fn test_input_empty_array() {
        let input: EmbeddingInput = serde_json::from_str(r#"[]"#).unwrap();
        assert!(input.is_empty());
    }

    #[test]
    fn test_request_roundtrip() {
        let req = EmbeddingRequest {
            model: "text-embedding-ada-002".to_string(),
            input: EmbeddingInput::Single("hello".to_string()),
            dimensions: Some(256),
            encoding_format: Some(EncodingFormat::Base64),
            user: Some("test-user".to_string()),
            truncation: Some(Truncation {
                mode: TruncationMode::Start,
                max_tokens: 64,
            }),
            provider_options: Some(serde_json::Map::from_iter([(
                "output_dtype".to_string(),
                serde_json::json!("int8"),
            )])),
        };
        let json = serde_json::to_string(&req).unwrap();
        let parsed: EmbeddingRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, req);
    }

    #[test]
    fn test_request_validate_empty_model() {
        let req = EmbeddingRequest {
            model: String::new(),
            input: EmbeddingInput::Single("hello".to_string()),
            ..Default::default()
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_request_validate_empty_input() {
        let req = EmbeddingRequest {
            model: "model".to_string(),
            input: EmbeddingInput::Multiple(vec![]),
            ..Default::default()
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_request_validate_empty_string_element() {
        let req = EmbeddingRequest {
            model: "model".to_string(),
            input: EmbeddingInput::Multiple(vec!["".to_string()]),
            ..Default::default()
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_request_validate_whitespace_allowed() {
        let req = EmbeddingRequest {
            model: "model".to_string(),
            input: EmbeddingInput::Single("   ".to_string()),
            ..Default::default()
        };
        assert!(req.validate().is_ok());
    }

    #[test]
    fn test_request_validate_dimensions_zero() {
        let req = EmbeddingRequest {
            model: "model".to_string(),
            input: EmbeddingInput::Single("hello".to_string()),
            dimensions: Some(0),
            ..Default::default()
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_estimated_tokens() {
        let input = EmbeddingInput::Single("hello world".to_string());
        // 11 chars / 4 = 2 (integer division), max(1) = 2
        assert_eq!(input.estimated_tokens(), 2);

        let empty = EmbeddingInput::Single(String::new());
        // 0 chars / 4 = 0, max(1) = 1
        assert_eq!(empty.estimated_tokens(), 1);
        assert_eq!(input.estimated_tokens(), 2);
    }

    #[test]
    fn test_response_to_usage() {
        let resp = EmbeddingResponse {
            usage: EmbeddingUsage {
                prompt_tokens: 100,
                total_tokens: 100,
            },
            ..Default::default()
        };
        let usage = resp.to_usage();
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.output_tokens, 0);
    }

    async fn count(text: &str) -> usize {
        OpenAiTokenizer
            .count_tokens(&TokenCountInput::Prompt {
                model: "m".to_string(),
                text: text.to_string(),
            })
            .await
            .unwrap()
            .count
    }

    #[test]
    fn test_truncation_serde_roundtrip() {
        let truncation = Truncation {
            mode: TruncationMode::Start,
            max_tokens: 128,
        };
        let json = serde_json::to_string(&truncation).unwrap();
        assert!(json.contains("\"start\""));
        let parsed: Truncation = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, truncation);
        assert_eq!(TruncationMode::default(), TruncationMode::End);

        // `mode` is optional and defaults to `end`.
        let parsed: Truncation = serde_json::from_str(r#"{"max_tokens": 512}"#).unwrap();
        assert_eq!(parsed.mode, TruncationMode::End);
        assert_eq!(parsed.max_tokens, 512);
    }

    #[test]
    fn test_validate_rejects_truncation_zero() {
        let req = EmbeddingRequest {
            model: "model".to_string(),
            input: EmbeddingInput::Single("hello".to_string()),
            truncation: Some(Truncation {
                mode: TruncationMode::End,
                max_tokens: 0,
            }),
            ..Default::default()
        };
        assert!(req.validate().is_err());
    }

    #[test]
    fn test_validate_rejects_reserved_provider_option() {
        let mut options = serde_json::Map::new();
        options.insert("model".to_string(), serde_json::json!("other"));
        let req = EmbeddingRequest {
            model: "model".to_string(),
            input: EmbeddingInput::Single("hello".to_string()),
            provider_options: Some(options),
            ..Default::default()
        };
        assert!(req.validate().is_err());
    }

    #[tokio::test]
    async fn test_truncate_end_keeps_head_under_budget() {
        let mut input = EmbeddingInput::Single(format!("HEAD_UNIQUE{}", "x".repeat(1000)));
        let stats = truncate_input(
            &mut input,
            Truncation {
                mode: TruncationMode::End,
                max_tokens: 5,
            },
            "m",
        )
        .await
        .unwrap();

        let text = input.texts()[0].to_string();
        assert!(text.starts_with("HEAD_UNIQUE"));
        assert!(text.len() < 1011);
        assert!(count(&text).await <= 5);
        assert_eq!(stats.truncated_inputs, 1);
    }

    #[tokio::test]
    async fn test_truncate_start_keeps_tail() {
        let mut input = EmbeddingInput::Single(format!("{}UNIQUE_TAIL", "x".repeat(1000)));
        truncate_input(
            &mut input,
            Truncation {
                mode: TruncationMode::Start,
                max_tokens: 5,
            },
            "m",
        )
        .await
        .unwrap();

        let text = input.texts()[0].to_string();
        assert!(text.ends_with("UNIQUE_TAIL"));
        assert!(text.len() < 1011);
        assert!(count(&text).await <= 5);
    }

    #[tokio::test]
    async fn test_truncate_error_only_when_over() {
        let long = "x".repeat(1000);
        let mut input = EmbeddingInput::Single(long);
        let err = truncate_input(
            &mut input,
            Truncation {
                mode: TruncationMode::Error,
                max_tokens: 5,
            },
            "m",
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("exceeding max_tokens"));

        let mut short = EmbeddingInput::Single("hi".to_string());
        assert!(truncate_input(
            &mut short,
            Truncation {
                mode: TruncationMode::Error,
                max_tokens: 5,
            },
            "m",
        )
        .await
        .is_ok());
    }

    #[tokio::test]
    async fn test_truncate_noop_when_under_budget() {
        let mut input = EmbeddingInput::Single("hello world".to_string());
        let original = input.texts()[0].to_string();
        let stats = truncate_input(
            &mut input,
            Truncation {
                mode: TruncationMode::End,
                max_tokens: 1000,
            },
            "m",
        )
        .await
        .unwrap();
        assert_eq!(input.texts()[0], original);
        assert_eq!(stats.truncated_inputs, 0);
    }

    #[tokio::test]
    async fn test_truncate_multibyte_is_valid_utf8() {
        let mut input = EmbeddingInput::Single("日本語のテキスト".repeat(100));
        truncate_input(
            &mut input,
            Truncation {
                mode: TruncationMode::End,
                max_tokens: 3,
            },
            "m",
        )
        .await
        .unwrap();
        let text = input.texts()[0].to_string();
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());
        assert!(count(&text).await <= 3);
    }

    struct TwoTokensPerChar;

    #[async_trait::async_trait]
    impl Tokenizer for TwoTokensPerChar {
        async fn count_tokens(
            &self,
            input: &TokenCountInput,
        ) -> Result<crate::tokenizer::TokenCountResult, String> {
            let text = match input {
                TokenCountInput::Prompt { text, .. } => text,
                TokenCountInput::Messages { .. } => "",
            };
            Ok(crate::tokenizer::TokenCountResult {
                count: text.chars().count() * 2,
                source: crate::tokenizer::TokenizerSource::Naive,
                max_model_len: None,
                cached: false,
            })
        }

        fn source(&self) -> crate::tokenizer::TokenizerSource {
            crate::tokenizer::TokenizerSource::Naive
        }
    }

    #[tokio::test]
    async fn test_truncate_max_tokens_too_small_errors() {
        let mut input = EmbeddingInput::Single("hello".to_string());
        let err = truncate_input_with(
            &mut input,
            Truncation {
                mode: TruncationMode::End,
                max_tokens: 1,
            },
            "m",
            &TwoTokensPerChar,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("too small"));
    }
}
