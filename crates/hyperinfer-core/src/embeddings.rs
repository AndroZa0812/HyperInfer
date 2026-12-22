//! OpenAI-compatible embedding request/response types.

use serde::{Deserialize, Serialize};

use crate::error::HyperInferError;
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
        Ok(())
    }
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
}
