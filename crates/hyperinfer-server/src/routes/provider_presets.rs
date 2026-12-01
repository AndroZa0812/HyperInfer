//! Server-driven provider presets for discovery, defaults, and UI hints.

use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;

use crate::auth::RequireAdmin;

#[derive(Debug, Clone, Serialize)]
pub struct TokenizerCapability {
    pub supported: bool,
    pub default_kind: String,
    pub protocol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderPreset {
    pub id: String,
    pub label: String,
    pub default_base_url: String,
    pub is_local: bool,
    pub api_key_required: bool,
    pub api_shape: String,
    pub supports_discovery: bool,
    pub default_zero_cost: bool,
    pub tokenizer: TokenizerCapability,
}

pub fn builtin_provider_presets() -> Vec<ProviderPreset> {
    vec![
        ProviderPreset {
            id: "openai".to_string(),
            label: "OpenAI".to_string(),
            default_base_url: "https://api.openai.com/v1".to_string(),
            is_local: false,
            api_key_required: true,
            api_shape: "openai".to_string(),
            supports_discovery: true,
            default_zero_cost: false,
            tokenizer: TokenizerCapability {
                supported: true,
                default_kind: "openai".to_string(),
                protocol: "openai".to_string(),
                endpoint_path: None,
            },
        },
        ProviderPreset {
            id: "anthropic".to_string(),
            label: "Anthropic".to_string(),
            default_base_url: "https://api.anthropic.com".to_string(),
            is_local: false,
            api_key_required: true,
            api_shape: "anthropic".to_string(),
            supports_discovery: true,
            default_zero_cost: false,
            tokenizer: TokenizerCapability {
                supported: true,
                default_kind: "provider".to_string(),
                protocol: "anthropic".to_string(),
                endpoint_path: Some("/v1/messages/count_tokens".to_string()),
            },
        },
        ProviderPreset {
            id: "gemini".to_string(),
            label: "Google Gemini".to_string(),
            default_base_url: "https://generativelanguage.googleapis.com".to_string(),
            is_local: false,
            api_key_required: true,
            api_shape: "gemini".to_string(),
            supports_discovery: true,
            default_zero_cost: false,
            tokenizer: TokenizerCapability {
                supported: true,
                default_kind: "provider".to_string(),
                protocol: "gemini".to_string(),
                endpoint_path: Some("/v1beta/models/{model}:countTokens".to_string()),
            },
        },
        ProviderPreset {
            id: "ollama".to_string(),
            label: "Ollama".to_string(),
            default_base_url: "http://localhost:11434".to_string(),
            is_local: true,
            api_key_required: false,
            api_shape: "ollama".to_string(),
            supports_discovery: true,
            default_zero_cost: true,
            tokenizer: TokenizerCapability {
                supported: true,
                default_kind: "openai".to_string(),
                protocol: "auto".to_string(),
                endpoint_path: None,
            },
        },
        ProviderPreset {
            id: "llamacpp".to_string(),
            label: "llama.cpp".to_string(),
            default_base_url: "http://localhost:8080/v1".to_string(),
            is_local: true,
            api_key_required: false,
            api_shape: "openai".to_string(),
            supports_discovery: true,
            default_zero_cost: true,
            tokenizer: TokenizerCapability {
                supported: true,
                default_kind: "provider".to_string(),
                protocol: "llama_cpp".to_string(),
                endpoint_path: Some("/tokenize".to_string()),
            },
        },
        ProviderPreset {
            id: "vllm".to_string(),
            label: "vLLM".to_string(),
            default_base_url: "http://localhost:8000/v1".to_string(),
            is_local: true,
            api_key_required: false,
            api_shape: "openai".to_string(),
            supports_discovery: true,
            default_zero_cost: true,
            tokenizer: TokenizerCapability {
                supported: true,
                default_kind: "provider".to_string(),
                protocol: "vllm".to_string(),
                endpoint_path: Some("/tokenize".to_string()),
            },
        },
        ProviderPreset {
            id: "lmstudio".to_string(),
            label: "LM Studio".to_string(),
            default_base_url: "http://localhost:1234/v1".to_string(),
            is_local: true,
            api_key_required: false,
            api_shape: "openai".to_string(),
            supports_discovery: true,
            default_zero_cost: true,
            tokenizer: TokenizerCapability {
                supported: true,
                default_kind: "openai".to_string(),
                protocol: "auto".to_string(),
                endpoint_path: None,
            },
        },
        ProviderPreset {
            id: "openai-compatible".to_string(),
            label: "OpenAI-Compatible".to_string(),
            default_base_url: "".to_string(),
            is_local: true,
            api_key_required: false,
            api_shape: "openai".to_string(),
            supports_discovery: true,
            default_zero_cost: true,
            tokenizer: TokenizerCapability {
                supported: true,
                default_kind: "openai".to_string(),
                protocol: "auto".to_string(),
                endpoint_path: None,
            },
        },
    ]
}

pub fn find_provider_preset(id: &str) -> Option<ProviderPreset> {
    let normalized = id.to_lowercase();
    let normalized = if normalized == "llama.cpp" {
        "llamacpp".to_string()
    } else if normalized == "lm-studio" {
        "lmstudio".to_string()
    } else if normalized == "google" {
        "gemini".to_string()
    } else {
        normalized
    };

    builtin_provider_presets()
        .into_iter()
        .find(|p| p.id == normalized)
}

#[derive(Serialize)]
pub struct ProviderPresetsResponse {
    providers: Vec<ProviderPreset>,
    allow_localhost_upstreams: bool,
}

pub async fn list_provider_presets(
    _admin: RequireAdmin,
) -> Result<Json<ProviderPresetsResponse>, (StatusCode, String)> {
    Ok(Json(ProviderPresetsResponse {
        providers: builtin_provider_presets(),
        allow_localhost_upstreams: crate::proxy::allow_localhost_upstreams(),
    }))
}
