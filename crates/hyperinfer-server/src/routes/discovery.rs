//! Live model discovery for local and OpenAI-compatible providers.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::proxy::allow_localhost_upstreams;

pub use hyperinfer_core::DiscoveredModel;

#[derive(Debug, Clone, Serialize)]
pub struct LocalDiscoveryResult {
    pub provider: String,
    pub base_url: String,
    pub models: Vec<DiscoveredModel>,
    pub tokenizer_supported: bool,
    pub tokenizer_endpoint: Option<String>,
}

/// Parse Ollama's `/api/tags` response into discovered models.
pub fn parse_ollama_tags(raw: &str) -> Result<Vec<DiscoveredModel>, String> {
    #[derive(Deserialize)]
    struct OllamaTags {
        models: Vec<OllamaModelEntry>,
    }

    #[derive(Deserialize)]
    struct OllamaModelEntry {
        name: String,
        #[serde(default)]
        digest: Option<String>,
        #[serde(default)]
        size: Option<u64>,
        #[serde(default)]
        modified_at: Option<String>,
    }

    let tags: OllamaTags =
        serde_json::from_str(raw).map_err(|e| format!("Failed to parse Ollama tags: {e}"))?;

    let mut models = Vec::new();
    for entry in tags.models {
        let mut metadata = serde_json::json!({});
        if let Some(digest) = entry.digest {
            metadata["digest"] = serde_json::Value::String(digest);
        }
        if let Some(size) = entry.size {
            metadata["size_bytes"] = serde_json::Value::Number(serde_json::Number::from(size));
        }
        if let Some(modified) = entry.modified_at {
            metadata["modified_at"] = serde_json::Value::String(modified);
        }

        models.push(DiscoveredModel {
            id: entry.name,
            provider: "ollama".to_string(),
            display_name: None,
            context_window: None,
            pricing: None,
            modality: Default::default(),
        });
    }

    Ok(models)
}

/// Parse Ollama's `/api/show` response to extract context window.
pub fn parse_ollama_show_context_window(raw: &str) -> Option<usize> {
    #[derive(Deserialize)]
    struct OllamaShow {
        #[serde(default)]
        model_info: Option<serde_json::Value>,
        #[serde(default)]
        parameters: Option<String>,
    }

    let show: OllamaShow = match serde_json::from_str(raw) {
        Ok(s) => s,
        Err(_) => return None,
    };

    if let Some(info) = show.model_info {
        if let Some(obj) = info.as_object() {
            for (key, value) in obj {
                if key.ends_with(".context_length") || key == "num_ctx" {
                    if let Some(n) = value.as_u64() {
                        return Some(n as usize);
                    }
                }
            }
        }
    }

    if let Some(params) = show.parameters {
        for line in params.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("num_ctx") {
                if let Some(val) = trimmed.split_whitespace().nth(1) {
                    if let Ok(n) = val.parse::<usize>() {
                        return Some(n);
                    }
                }
            }
        }
    }

    None
}

/// Parse OpenAI-compatible `/v1/models` response into discovered models.
pub fn parse_openai_models(provider: &str, raw: &str) -> Result<Vec<DiscoveredModel>, String> {
    #[derive(Deserialize)]
    struct OpenAiModels {
        data: Vec<OpenAiModelEntry>,
    }

    #[derive(Deserialize)]
    struct OpenAiModelEntry {
        id: String,
        #[serde(default)]
        max_model_len: Option<usize>,
        #[serde(default)]
        context_length: Option<usize>,
        #[serde(default)]
        max_tokens: Option<usize>,
    }

    let models_resp: OpenAiModels =
        serde_json::from_str(raw).map_err(|e| format!("Failed to parse OpenAI models: {e}"))?;

    let mut models = Vec::new();
    for entry in models_resp.data {
        let context_window = entry
            .max_model_len
            .or(entry.context_length)
            .or(entry.max_tokens);

        models.push(DiscoveredModel {
            id: entry.id,
            provider: provider.to_string(),
            display_name: None,
            context_window,
            pricing: None,
            modality: Default::default(),
        });
    }

    Ok(models)
}

/// Check if localhost discovery is allowed via environment variables.
pub fn discovery_allow_localhost() -> bool {
    allow_localhost_upstreams()
        || std::env::var("ALLOW_LOCALHOST_PROVIDERS")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false)
}

/// Build a reqwest client for discovery with appropriate SSRF protection.
pub fn build_discovery_client(
    allow_localhost: bool,
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    let builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout);

    let client = if allow_localhost {
        builder
            .dns_resolver(std::sync::Arc::new(
                crate::safe_resolver::LocalhostSafeResolver,
            ))
            .build()
    } else {
        builder
            .dns_resolver(std::sync::Arc::new(crate::safe_resolver::SafeResolver))
            .build()
    };

    client.map_err(|e| format!("Failed to build discovery HTTP client: {e}"))
}

// Implementation lives in discovery_impl.rs
pub use super::discovery_impl::discover_local_or_compatible;

#[cfg(test)]
#[path = "discovery_tests.rs"]
mod tests;
