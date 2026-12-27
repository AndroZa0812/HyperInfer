//! Embedding abstraction for hybrid BM25+vector memory search.

use super::MemoryError;
use async_trait::async_trait;
use hyperinfer_client::HyperInferClient;
use hyperinfer_core::{EmbeddingInput, EmbeddingRequest};
use std::sync::Arc;

/// Trait for embedding text into dense vectors.
#[async_trait]
pub trait Embedder: Send + Sync {
    /// The model name used for embeddings (used for versioning in the DB).
    fn model_name(&self) -> &str;

    /// Optional configured output dimensions (used to detect stale vectors on dimension change).
    fn dimensions(&self) -> Option<usize> {
        None
    }

    /// Embed a document for storage.
    async fn embed_document(&self, text: &str) -> Result<Vec<f32>, MemoryError>;

    /// Embed a query for search. Default implementation calls `embed_document`.
    /// Override if query prefixing is needed.
    async fn embed_query(&self, text: &str) -> Result<Vec<f32>, MemoryError> {
        self.embed_document(text).await
    }

    /// Embed multiple texts in a batch. Default implementation loops.
    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, MemoryError> {
        let mut results = Vec::with_capacity(texts.len());
        for text in texts {
            results.push(self.embed_document(text).await?);
        }
        Ok(results)
    }
}

/// Embedder that calls the HyperInfer API.
pub struct ClientEmbedder {
    client: Arc<HyperInferClient>,
    api_key: String,
    model: String,
    dimensions: Option<u32>,
    max_tokens: Option<u32>,
    query_prefix: Option<String>,
}

impl ClientEmbedder {
    pub fn new(
        client: Arc<HyperInferClient>,
        api_key: String,
        model: String,
        dimensions: Option<u32>,
        max_tokens: Option<u32>,
        query_prefix: Option<String>,
    ) -> Self {
        Self {
            client,
            api_key,
            model,
            dimensions,
            max_tokens,
            query_prefix,
        }
    }

    fn build_request(&self, input: EmbeddingInput) -> EmbeddingRequest {
        EmbeddingRequest {
            model: self.model.clone(),
            input,
            dimensions: self.dimensions,
            truncation: self.max_tokens.map(|max| hyperinfer_core::Truncation {
                mode: hyperinfer_core::TruncationMode::End,
                max_tokens: max,
            }),
            ..Default::default()
        }
    }
}

#[async_trait]
impl Embedder for ClientEmbedder {
    fn model_name(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> Option<usize> {
        self.dimensions.map(|d| d as usize)
    }

    async fn embed_document(&self, text: &str) -> Result<Vec<f32>, MemoryError> {
        let input = EmbeddingInput::Single(text.to_string());
        let request = self.build_request(input);
        let response = self
            .client
            .embed(&self.api_key, request)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "embedding request failed");
                MemoryError::EmbeddingUnavailable
            })?;

        if response.data.is_empty() {
            return Err(MemoryError::EmbeddingUnavailable);
        }

        Ok(response.data[0].embedding.clone())
    }

    async fn embed_query(&self, text: &str) -> Result<Vec<f32>, MemoryError> {
        if let Some(prefix) = &self.query_prefix {
            let prefixed = format!("{prefix}{text}");
            return self.embed_document(&prefixed).await;
        }
        self.embed_document(text).await
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, MemoryError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let input = EmbeddingInput::Multiple(texts.to_vec());
        let request = self.build_request(input);
        let response = self
            .client
            .embed(&self.api_key, request)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "batch embedding request failed");
                MemoryError::EmbeddingUnavailable
            })?;

        if response.data.len() != texts.len() {
            return Err(MemoryError::EmbeddingUnavailable);
        }

        Ok(response.data.into_iter().map(|d| d.embedding).collect())
    }
}

/// Encode a float32 vector to little-endian bytes for SQLite BLOB storage.
pub fn encode_embedding(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &f in vec {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    bytes
}

/// Decode a little-endian byte slice back to a float32 vector.
/// Returns None if the length is not a multiple of 4.
pub fn decode_embedding(bytes: &[u8]) -> Option<Vec<f32>> {
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut vec = Vec::with_capacity(bytes.len() / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let mut buf = [0u8; 4];
        buf.copy_from_slice(&bytes[i..i + 4]);
        vec.push(f32::from_le_bytes(buf));
        i += 4;
    }
    Some(vec)
}

/// Compute cosine similarity between two vectors.
/// Returns 0.0 if vectors are empty, mismatched in length, or have zero norm.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return 0.0;
    }

    let mut dot = 0.0f32;
    let mut norm_a = 0.0f32;
    let mut norm_b = 0.0f32;

    for i in 0..a.len() {
        dot += a[i] * b[i];
        norm_a += a[i] * a[i];
        norm_b += b[i] * b[i];
    }

    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }

    dot / (norm_a.sqrt() * norm_b.sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_roundtrip() {
        let original = vec![0.1, 0.2, 0.3, -0.5, 1.0];
        let encoded = encode_embedding(&original);
        assert_eq!(encoded.len(), original.len() * 4);
        let decoded = decode_embedding(&encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn decode_invalid_length_returns_none() {
        assert!(decode_embedding(&[1, 2, 3]).is_none());
    }

    #[test]
    fn cosine_similarity_identical_vectors() {
        let v = vec![1.0, 2.0, 3.0];
        assert!((cosine_similarity(&v, &v) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_similarity_orthogonal_vectors() {
        let a = vec![1.0, 0.0];
        let b = vec![0.0, 1.0];
        assert!((cosine_similarity(&a, &b) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_similarity_opposite_vectors() {
        let a = vec![1.0, 0.0];
        let b = vec![-1.0, 0.0];
        assert!((cosine_similarity(&a, &b) - (-1.0)).abs() < 1e-6);
    }

    #[test]
    fn cosine_similarity_empty_or_mismatched() {
        assert_eq!(cosine_similarity(&[], &[1.0]), 0.0);
        assert_eq!(cosine_similarity(&[1.0], &[]), 0.0);
        assert_eq!(cosine_similarity(&[1.0, 2.0], &[1.0]), 0.0);
    }

    #[test]
    fn cosine_similarity_zero_norm() {
        let a = vec![0.0, 0.0];
        let b = vec![1.0, 2.0];
        assert_eq!(cosine_similarity(&a, &b), 0.0);
    }
}
