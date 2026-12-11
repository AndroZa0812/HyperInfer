//! Shared provider preset catalog for HyperInfer and HyperCode.
//!
//! One source of truth describing preconfigured providers — local runtimes,
//! hosted OpenAI-compatible APIs, and subscription "plan" gateways — so the
//! server's admin/catalog REST surface (PR 2) and HyperCode's
//! `hypercode providers` command (PR 1) render the same list. Pure data:
//! no HTTP, no features.

use serde::Serialize;

/// Tokenizer capability advertised by a provider preset.
///
/// Field names are identical to the server's historical
/// `routes::provider_presets::TokenizerCapability` so the server can
/// re-export this type without breaking its REST contract.
#[derive(Debug, Clone, Serialize)]
pub struct TokenizerCapability {
    pub supported: bool,
    pub default_kind: String,
    pub protocol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_path: Option<String>,
}

/// Coarse category driving HyperCode's default-endpoint priority and the
/// server dashboard's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PresetKind {
    Local,
    Gateway,
    Custom,
}

/// One preconfigured provider.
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
    pub kind: PresetKind,
    /// Human-facing note (plan caveats, free tiers, billing).
    pub notes: String,
    /// Where the user gets the key, shown in prompts and listings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
    /// Disabled presets are listed with their note but refuse `add`.
    pub enabled: bool,
    /// The upstream requires a stable per-client session header
    /// (`x-opencode-session`); HyperCode generates one on `add`.
    pub requires_session_header: bool,
}

fn tok(default_kind: &str, protocol: &str, endpoint_path: Option<&str>) -> TokenizerCapability {
    TokenizerCapability {
        supported: true,
        default_kind: default_kind.to_string(),
        protocol: protocol.to_string(),
        endpoint_path: endpoint_path.map(|p| p.to_string()),
    }
}

#[allow(clippy::too_many_arguments)] // flat catalog-listing helper; a builder would be ceremony
fn preset(
    id: &str,
    label: &str,
    default_base_url: &str,
    is_local: bool,
    api_key_required: bool,
    api_shape: &str,
    supports_discovery: bool,
    default_zero_cost: bool,
    tokenizer: TokenizerCapability,
    kind: PresetKind,
    notes: &str,
    key_hint: Option<&str>,
    enabled: bool,
    requires_session_header: bool,
) -> ProviderPreset {
    ProviderPreset {
        id: id.to_string(),
        label: label.to_string(),
        default_base_url: default_base_url.to_string(),
        is_local,
        api_key_required,
        api_shape: api_shape.to_string(),
        supports_discovery,
        default_zero_cost,
        tokenizer,
        kind,
        notes: notes.to_string(),
        key_hint: key_hint.map(|h| h.to_string()),
        enabled,
        requires_session_header,
    }
}

/// The built-in preset catalog.
///
/// Entries `openai` through `openai-compatible` are preserved verbatim from
/// the server's historical hardcoded list (ids, URLs, fields) so existing
/// consumers keep rendering identically; the remaining entries are the
/// additions shared by both sides.
pub fn builtin_provider_presets() -> Vec<ProviderPreset> {
    vec![
        preset(
            "openai",
            "OpenAI",
            "https://api.openai.com/v1",
            false,
            true,
            "openai",
            true,
            false,
            tok("openai", "openai", None),
            PresetKind::Custom,
            "Cloud API key. Max/Ultra/Team plans include monthly Console API \
             credits that a plain API key spends first.",
            Some("sk-… from platform.openai.com"),
            true,
            false,
        ),
        preset(
            "anthropic",
            "Anthropic",
            "https://api.anthropic.com",
            false,
            true,
            "anthropic",
            true,
            false,
            tok("provider", "anthropic", Some("/v1/messages/count_tokens")),
            PresetKind::Custom,
            "Cloud API key. Plan subscription tokens (claude setup-token) are \
             blocked for third-party tools — use a Console key; Max/Ultra/Team \
             plans include monthly API credits.",
            Some("sk-ant-… from console.anthropic.com"),
            true,
            false,
        ),
        preset(
            "gemini",
            "Google Gemini",
            "https://generativelanguage.googleapis.com",
            false,
            true,
            "gemini",
            true,
            false,
            tok(
                "provider",
                "gemini",
                Some("/v1beta/models/{model}:countTokens"),
            ),
            PresetKind::Custom,
            "Cloud API key. Consumer Google AI plans cannot be connected from \
             third-party tools (Google's stated position) — API key only.",
            Some("AIza… from aistudio.google.com"),
            true,
            false,
        ),
        preset(
            "ollama",
            "Ollama",
            "http://localhost:11434",
            true,
            false,
            "ollama",
            true,
            true,
            tok("openai", "auto", None),
            PresetKind::Local,
            "Local models; no key needed.",
            None,
            true,
            false,
        ),
        preset(
            "llamacpp",
            "llama.cpp",
            "http://localhost:8080/v1",
            true,
            false,
            "openai",
            true,
            true,
            tok("provider", "llama_cpp", Some("/tokenize")),
            PresetKind::Local,
            "llama-server; no key needed.",
            None,
            true,
            false,
        ),
        preset(
            "vllm",
            "vLLM",
            "http://localhost:8000/v1",
            true,
            false,
            "openai",
            true,
            true,
            tok("provider", "vllm", Some("/tokenize")),
            PresetKind::Local,
            "Local vLLM server; no key needed.",
            None,
            true,
            false,
        ),
        preset(
            "lmstudio",
            "LM Studio",
            "http://localhost:1234/v1",
            true,
            false,
            "openai",
            true,
            true,
            tok("openai", "auto", None),
            PresetKind::Local,
            "Local LM Studio server; no key needed.",
            None,
            true,
            false,
        ),
        preset(
            "openai-compatible",
            "OpenAI-Compatible",
            "",
            false,
            false,
            "openai",
            true,
            true,
            tok("openai", "auto", None),
            PresetKind::Custom,
            "Any OpenAI-compatible endpoint; requires --url (optionally --key).",
            None,
            true,
            false,
        ),
        preset(
            "nim",
            "NVIDIA NIM (hosted)",
            "https://integrate.api.nvidia.com/v1",
            false,
            true,
            "openai",
            true,
            false,
            tok("openai", "openai", None),
            PresetKind::Custom,
            "NVIDIA API catalog; new accounts get free trial credits. Models \
             are namespaced ids like nvidia/nemotron-3.5-super-vl-120b-a12b.",
            Some("nvapi-… from build.nvidia.com → API Keys"),
            true,
            false,
        ),
        preset(
            "nim-local",
            "NVIDIA NIM (self-hosted)",
            "http://localhost:8000/v1",
            true,
            false,
            "openai",
            true,
            true,
            tok("openai", "openai", None),
            PresetKind::Local,
            "Self-hosted NIM container; no key needed.",
            None,
            true,
            false,
        ),
        preset(
            "opencode-zen",
            "OpenCode Zen (pay-as-you-go)",
            "https://opencode.ai/inference/openai",
            false,
            true,
            "openai",
            true,
            false,
            tok("openai", "openai", None),
            PresetKind::Gateway,
            "OpenCode Console credits (pay-as-you-go). Legacy base \
             https://opencode.ai/zen still serves some workspaces — pass \
             --url if models 404.",
            Some("oc_sk-… from the OpenCode Console → Personal API keys"),
            true,
            false,
        ),
        preset(
            "opencode-go",
            "OpenCode Go (subscription)",
            "https://opencode.ai/inference/go/openai",
            false,
            true,
            "openai",
            true,
            false,
            tok("openai", "openai", None),
            PresetKind::Gateway,
            "OpenCode Go subscription ($10/mo). The gateway requires a stable \
             x-opencode-session header — generated automatically on add. \
             Legacy base https://opencode.ai/zen/go remains as a --url fallback.",
            Some("oc_sk-… from the OpenCode Console (Go workspace key)"),
            true,
            true,
        ),
        preset(
            "nous-portal",
            "Nous Portal (Hermes plan)",
            "https://inference-api.nousresearch.com",
            false,
            true,
            "openai",
            true,
            false,
            tok("openai", "openai", None),
            PresetKind::Gateway,
            "Nous Portal subscription/pay-as-you-go credits; OpenAI-compatible \
             bearer-key endpoint (no OAuth).",
            Some("Portal API key from portal.nousresearch.com → API Keys"),
            true,
            false,
        ),
    ]
}

/// Resolve a preset by id, applying common aliases (case-insensitive).
pub fn find_provider_preset(id: &str) -> Option<ProviderPreset> {
    let normalized = id.to_lowercase();
    let normalized = match normalized.as_str() {
        "llama.cpp" | "llama-cpp" => "llamacpp".to_string(),
        "lm-studio" => "lmstudio".to_string(),
        "google" => "gemini".to_string(),
        "nvidia" => "nim".to_string(),
        "zen" => "opencode-zen".to_string(),
        "go" => "opencode-go".to_string(),
        other => other.to_string(),
    };

    builtin_provider_presets()
        .into_iter()
        .find(|p| p.id == normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_catalog_ids_complete_and_unique() {
        let presets = builtin_provider_presets();
        let ids: Vec<&str> = presets.iter().map(|p| p.id.as_str()).collect();
        let expected = [
            "openai",
            "anthropic",
            "gemini",
            "ollama",
            "llamacpp",
            "vllm",
            "lmstudio",
            "openai-compatible",
            "nim",
            "nim-local",
            "opencode-zen",
            "opencode-go",
            "nous-portal",
        ];
        for id in expected {
            assert!(ids.contains(&id), "preset missing: {id} (have {ids:?})");
        }
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "duplicate preset ids: {ids:?}");
        assert_eq!(presets.len(), expected.len());
    }

    #[test]
    fn test_every_preset_well_formed() {
        for p in builtin_provider_presets() {
            assert!(!p.label.is_empty(), "{} has empty label", p.id);
            assert!(
                !p.default_base_url.is_empty() || p.id == "openai-compatible",
                "{} has empty base url",
                p.id
            );
            assert_eq!(
                p.is_local,
                p.kind == PresetKind::Local,
                "{}: is_local does not match kind {:?}",
                p.id,
                p.kind
            );
            assert!(
                !p.id.contains('/') && p.id.chars().all(|c| c.is_ascii_lowercase() || c == '-'),
                "{}: ids must be lowercase-and-hyphen, slash-free",
                p.id
            );
            if !p.enabled {
                assert!(
                    !p.notes.is_empty(),
                    "{} is disabled without an explanatory note",
                    p.id
                );
            }
        }
    }

    #[test]
    fn test_opencode_go_is_the_only_session_header_preset() {
        let presets = builtin_provider_presets();
        let go = find_provider_preset("opencode-go").expect("opencode-go");
        assert!(go.requires_session_header);
        assert_eq!(go.kind, PresetKind::Gateway);
        assert!(
            go.notes.contains("x-opencode-session"),
            "notes should explain the session header"
        );
        assert_eq!(
            presets.iter().filter(|p| p.requires_session_header).count(),
            1,
            "only opencode-go should require a session header"
        );
    }

    #[test]
    fn test_preset_alias_resolution() {
        assert_eq!(find_provider_preset("LLAMA.CPP").unwrap().id, "llamacpp");
        assert_eq!(find_provider_preset("llama-cpp").unwrap().id, "llamacpp");
        assert_eq!(find_provider_preset("lm-studio").unwrap().id, "lmstudio");
        assert_eq!(find_provider_preset("google").unwrap().id, "gemini");
        assert_eq!(find_provider_preset("nvidia").unwrap().id, "nim");
        assert_eq!(find_provider_preset("zen").unwrap().id, "opencode-zen");
        assert_eq!(find_provider_preset("Go").unwrap().id, "opencode-go");
        assert!(find_provider_preset("nope").is_none());
    }

    #[test]
    fn test_nous_portal_is_enabled_and_key_based() {
        // Verified against Nous's own docs: bearer-key-only OpenAI-compatible
        // endpoint, no general OAuth server.
        let portal = find_provider_preset("nous-portal").expect("nous-portal");
        assert!(
            portal.enabled,
            "nous-portal is key-based and should be enabled"
        );
        assert_eq!(
            portal.default_base_url,
            "https://inference-api.nousresearch.com"
        );
        assert_eq!(portal.kind, PresetKind::Gateway);
    }

    #[test]
    fn test_opencode_bases_match_current_vendor_layout() {
        // The official Console docs serve Go from /inference/go with the
        // OpenAI chat path /openai/v1/chat/completions; providers append
        // "/v1/chat/completions" to the base, so the preset base ends at
        // ".../openai".
        assert_eq!(
            find_provider_preset("opencode-go")
                .unwrap()
                .default_base_url,
            "https://opencode.ai/inference/go/openai"
        );
        assert_eq!(
            find_provider_preset("opencode-zen")
                .unwrap()
                .default_base_url,
            "https://opencode.ai/inference/openai"
        );
    }

    #[test]
    fn test_cloud_presets_carry_plan_notes() {
        for id in ["openai", "anthropic", "gemini"] {
            let p = find_provider_preset(id).unwrap();
            assert!(p.api_key_required, "{id} should require a key");
            assert!(!p.notes.is_empty(), "{id} should explain the plan story");
        }
    }
}
