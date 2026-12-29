//! Model discovery — query configured providers for available models.

use crate::config::EffectiveRuntimeConfig;
use hyperinfer_core::DiscoveredModel;
use hyperinfer_providers::{init_default_registry, ProviderRegistry};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

/// Discover models from all configured providers.
///
/// Queries each provider that has an API key configured and returns
/// the combined list of available models.
///
/// Accepts optional CLI overrides to respect flags like `--model` and `--local-url`.
pub async fn discover_models(
    overrides: Option<&crate::config::CliConfigOverrides>,
) -> Result<Vec<DiscoveredModel>, String> {
    let store = crate::config::ConfigStore::default_location()?;
    let persisted = store.load()?;
    let default_overrides = crate::config::CliConfigOverrides::default();
    let cli_overrides = overrides.unwrap_or(&default_overrides);
    let effective = crate::config::resolve_effective_config(&persisted, cli_overrides, |key| {
        std::env::var(key).ok()
    })?;
    discover_models_from_config(&effective).await
}

/// Discover models from a specific effective config (preserves each cloud
/// provider's own timeout while bounding named endpoints at 5s).
pub async fn discover_models_from_config(
    effective: &EffectiveRuntimeConfig,
) -> Result<Vec<DiscoveredModel>, String> {
    discover_models_inner(effective, None, std::time::Duration::from_secs(5)).await
}

/// Discover models from all configured providers and named endpoints in
/// parallel, bounding each source individually by `per_source_timeout` so a
/// slow or offline endpoint never discards results from healthy ones.
pub async fn discover_models_from_config_with_timeout(
    effective: &EffectiveRuntimeConfig,
    per_source_timeout: std::time::Duration,
) -> Result<Vec<DiscoveredModel>, String> {
    discover_models_inner(effective, Some(per_source_timeout), per_source_timeout).await
}

async fn discover_models_inner(
    effective: &EffectiveRuntimeConfig,
    provider_timeout: Option<std::time::Duration>,
    endpoint_timeout: std::time::Duration,
) -> Result<Vec<DiscoveredModel>, String> {
    let registry = Arc::new(ProviderRegistry::new());
    init_default_registry(&registry);

    type DiscoveryFuture = std::pin::Pin<
        Box<
            dyn std::future::Future<Output = (String, Result<Vec<DiscoveredModel>, String>)> + Send,
        >,
    >;
    let mut tasks: Vec<DiscoveryFuture> = Vec::new();

    for (provider_name, api_key) in [
        ("openai", &effective.credentials.openai_api_key),
        ("anthropic", &effective.credentials.anthropic_api_key),
        ("gemini", &effective.credentials.gemini_api_key),
        ("antigravity", &effective.credentials.antigravity_api_key),
    ] {
        if let Some(api_key) = api_key {
            if let Some(provider) = registry.get(provider_name) {
                let api_key = api_key.clone();
                let label = provider_name.to_string();
                tasks.push(Box::pin(async move {
                    let res = match provider_timeout {
                        Some(limit) => {
                            match tokio::time::timeout(limit, provider.list_models(&api_key)).await
                            {
                                Ok(Ok(models)) => Ok(models),
                                Ok(Err(e)) => Err(e.to_string()),
                                Err(_) => Err(format!("timed out after {:?}", limit)),
                            }
                        }
                        None => provider
                            .list_models(&api_key)
                            .await
                            .map_err(|e| e.to_string()),
                    };
                    (label, res)
                }));
            }
        }
    }

    for endpoint in &effective.endpoints {
        let base_url = endpoint.base_url.clone();
        let api_key = endpoint
            .api_key
            .clone()
            .unwrap_or_else(|| format!("endpoint:{}", endpoint.name));
        let name = endpoint.name.clone();
        let headers: Vec<(String, String)> = endpoint
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        tasks.push(Box::pin(async move {
            let res = match tokio::time::timeout(
                endpoint_timeout,
                discover_endpoint_models_with_headers(
                    &base_url,
                    Some(&api_key),
                    &name,
                    endpoint_timeout,
                    &headers,
                ),
            )
            .await
            {
                Ok(r) => r,
                Err(_) => Err(format!("timed out after {:?}", endpoint_timeout)),
            };
            (format!("'{}' endpoint", name), res)
        }));
    }

    let mut all_models = Vec::new();
    for (label, result) in futures::future::join_all(tasks).await {
        match result {
            Ok(models) => all_models.extend(models),
            Err(e) => eprintln!("Warning: failed to discover {} models: {}", label, e),
        }
    }

    crate::context::register_discovered_context_windows(&all_models);
    Ok(all_models)
}

/// Discover models from an OpenAI-compatible endpoint.
pub async fn discover_endpoint_models(
    url: &str,
    api_key: Option<&str>,
    label: &str,
    timeout: std::time::Duration,
) -> Result<Vec<DiscoveredModel>, String> {
    discover_endpoint_models_with_headers(url, api_key, label, timeout, &[]).await
}

/// [`discover_endpoint_models`] with extra request headers (e.g. a preset's
/// `x-opencode-session`) attached to the models request.
pub async fn discover_endpoint_models_with_headers(
    url: &str,
    api_key: Option<&str>,
    label: &str,
    timeout: std::time::Duration,
    extra_headers: &[(String, String)],
) -> Result<Vec<DiscoveredModel>, String> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;

    let base = crate::config::normalize_endpoint_url(url);
    let endpoint = format!("{}/v1/models", base);
    let mut request = client.get(&endpoint);
    // Extras first so they can never clobber Authorization.
    for (name, value) in extra_headers {
        request = request.header(name, value);
    }

    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }

    let response = request
        .send()
        .await
        .map_err(|e| format!("Failed to fetch models from {}: {}", label, e))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        // Fall back to Ollama /api/tags for local endpoints
        if label == "local" {
            return discover_ollama_models(&client, &base, api_key, label).await;
        }
        return Err(format!(
            "Failed to fetch models from {} (HTTP {}): {}",
            label, status, body
        ));
    }

    let body = response
        .text()
        .await
        .map_err(|e| format!("Failed to read response from {}: {}", label, e))?;

    let parsed: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("Failed to parse models response from {}: {}", label, e))?;

    let mut models = Vec::new();
    if let Some(data) = parsed.get("data").and_then(|d| d.as_array()) {
        for item in data {
            if let Some(id) = item.get("id").and_then(|i| i.as_str()) {
                let context_window = extract_context_window(item);
                models.push(DiscoveredModel {
                    id: id.to_string(),
                    provider: label.to_string(),
                    display_name: None,
                    context_window,
                    pricing: None,
                    modality: Default::default(),
                });
            }
        }
    }

    // Fall back to Ollama /api/tags if /v1/models returned empty list for local
    if models.is_empty() && label == "local" {
        return discover_ollama_models(&client, &base, api_key, label).await;
    }

    Ok(models)
}

/// Extract context window from various response fields.
fn extract_context_window(item: &serde_json::Value) -> Option<usize> {
    // Try context_length first
    if let Some(v) = item.get("context_length").and_then(|v| v.as_u64()) {
        return Some(v as usize);
    }
    // Try max_model_len
    if let Some(v) = item.get("max_model_len").and_then(|v| v.as_u64()) {
        return Some(v as usize);
    }
    // Try meta.n_ctx
    if let Some(v) = item
        .get("meta")
        .and_then(|m| m.get("n_ctx"))
        .and_then(|v| v.as_u64())
    {
        return Some(v as usize);
    }
    // Try meta.n_ctx_train
    if let Some(v) = item
        .get("meta")
        .and_then(|m| m.get("n_ctx_train"))
        .and_then(|v| v.as_u64())
    {
        return Some(v as usize);
    }
    None
}

/// Discover models from Ollama's /api/tags endpoint.
async fn discover_ollama_models(
    client: &reqwest::Client,
    base: &str,
    api_key: Option<&str>,
    label: &str,
) -> Result<Vec<DiscoveredModel>, String> {
    let endpoint = format!("{}/api/tags", base);
    let mut request = client.get(&endpoint);

    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }

    let response = request
        .send()
        .await
        .map_err(|e| format!("Failed to fetch Ollama models from {}: {}", label, e))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "Failed to fetch Ollama models from {} (HTTP {}): {}",
            label, status, body
        ));
    }

    let body = response
        .text()
        .await
        .map_err(|e| format!("Failed to read Ollama response from {}: {}", label, e))?;

    let parsed: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("Failed to parse Ollama response from {}: {}", label, e))?;

    let mut models = Vec::new();
    if let Some(data) = parsed.get("models").and_then(|d| d.as_array()) {
        for item in data {
            // Try name first, then model
            let id = item
                .get("name")
                .and_then(|n| n.as_str())
                .or_else(|| item.get("model").and_then(|m| m.as_str()));
            if let Some(id) = id {
                models.push(DiscoveredModel {
                    id: id.to_string(),
                    provider: label.to_string(),
                    display_name: None,
                    context_window: None,
                    pricing: None,
                    modality: Default::default(),
                });
            }
        }
    }

    Ok(models)
}

/// Filter models by provider name or search term.
pub fn filter_models<'a>(
    models: &'a [DiscoveredModel],
    provider: Option<&'a str>,
    search: Option<&'a str>,
) -> Vec<&'a DiscoveredModel> {
    models
        .iter()
        .filter(|m| {
            if let Some(p) = provider {
                if m.provider != p {
                    return false;
                }
            }
            if let Some(s) = search {
                let s_lower = s.to_lowercase();
                let id_match = m.id.to_lowercase().contains(&s_lower);
                let name_match = m
                    .display_name
                    .as_ref()
                    .map(|n| n.to_lowercase().contains(&s_lower))
                    .unwrap_or(false);
                if !id_match && !name_match {
                    return false;
                }
            }
            true
        })
        .collect()
}

/// Format models grouped by provider for display.
pub fn format_model_list(models: &[&DiscoveredModel]) -> String {
    if models.is_empty() {
        return "No models found.".to_string();
    }

    // Group by provider
    let mut by_provider: HashMap<&str, Vec<&DiscoveredModel>> = HashMap::new();
    for m in models {
        by_provider.entry(&m.provider).or_default().push(m);
    }

    let mut output = String::new();
    let mut providers: Vec<&str> = by_provider.keys().cloned().collect();
    providers.sort();

    for provider in providers {
        let provider_models = by_provider.get(provider).unwrap();
        output.push_str(&format!("\n\x1b[1m{}\x1b[0m\n", provider));

        // Sort models by ID
        let mut sorted: Vec<&DiscoveredModel> = provider_models.to_vec();
        sorted.sort_by(|a, b| a.id.cmp(&b.id));

        for m in sorted {
            let mut line = format!("  \x1b[36m{}\x1b[0m", m.id);

            if let Some(window) = m.context_window {
                line.push_str(&format!("  \x1b[90m(context: {})\x1b[0m", window));
            }

            if let Some(pricing) = &m.pricing {
                let input = pricing.input_per_1m_usd;
                let output = pricing.output_per_1m_usd;
                line.push_str(&format!(
                    "  \x1b[90m(${:.2}/${:.2} per 1M)\x1b[0m",
                    input, output
                ));
            }

            output.push_str(&line);
            output.push('\n');
        }
    }

    output
}

/// CLI handler for the `models` subcommand.
pub async fn handle_models_command(
    provider: Option<String>,
    search: Option<String>,
    overrides: Option<&crate::config::CliConfigOverrides>,
) -> Result<String, String> {
    let provider_filter = provider.as_deref();
    let search_filter = search.as_deref();

    let models = discover_models(overrides).await?;
    let filtered = filter_models(&models, provider_filter, search_filter);

    let header = if provider_filter.is_some() || search_filter.is_some() {
        format!("Discovered {} model(s) matching filters:\n", filtered.len())
    } else {
        format!(
            "Discovered {} model(s) across all configured providers:\n",
            filtered.len()
        )
    };

    Ok(format!("{}{}", header, format_model_list(&filtered)))
}

/// Detailed model info with source tracking.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveredModelInfo {
    pub id: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<usize>,
    pub source: String,
}

/// Response from detailed model discovery.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ModelDiscoveryResponse {
    pub models: Vec<DiscoveredModelInfo>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub cached: bool,
}

/// Discover models with detailed info, enrichment, and deduplication.
pub async fn discover_models_detailed(
    effective: &EffectiveRuntimeConfig,
    catalog: Option<&hyperinfer_core::ModelCatalog>,
) -> ModelDiscoveryResponse {
    let mut response = ModelDiscoveryResponse::default();
    let timeout = std::time::Duration::from_secs(5);

    // Discover from every named endpoint (labels = endpoint names).
    for endpoint in &effective.endpoints {
        let api_key = endpoint
            .api_key
            .clone()
            .unwrap_or_else(|| format!("endpoint:{}", endpoint.name));
        let headers: Vec<(String, String)> = endpoint
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        match discover_endpoint_models_with_headers(
            &endpoint.base_url,
            Some(&api_key),
            &endpoint.name,
            timeout,
            &headers,
        )
        .await
        {
            Ok(models) => {
                for m in models {
                    response.models.push(DiscoveredModelInfo {
                        id: m.id,
                        provider: endpoint.name.clone(),
                        display_name: m.display_name,
                        context_window: m.context_window,
                        max_output_tokens: None,
                        source: "live".to_string(),
                    });
                }
            }
            Err(e) => {
                response.warnings.push(format!("{}: {}", endpoint.name, e));
            }
        }
    }

    // Discover from cloud providers
    let registry = Arc::new(ProviderRegistry::new());
    init_default_registry(&registry);

    let cloud_providers = [
        ("openai", &effective.credentials.openai_api_key),
        ("anthropic", &effective.credentials.anthropic_api_key),
        ("gemini", &effective.credentials.gemini_api_key),
        ("antigravity", &effective.credentials.antigravity_api_key),
    ];

    for (name, api_key) in &cloud_providers {
        if let Some(key) = api_key {
            if let Some(provider) = registry.get(name) {
                match provider.list_models(key).await {
                    Ok(models) => {
                        for m in models {
                            response.models.push(DiscoveredModelInfo {
                                id: m.id,
                                provider: name.to_string(),
                                display_name: m.display_name,
                                context_window: m.context_window,
                                max_output_tokens: None,
                                source: "live".to_string(),
                            });
                        }
                    }
                    Err(e) => {
                        response.warnings.push(format!("{}: {}", name, e));
                        // Fall back to catalog
                        if let Some(cat) = catalog {
                            for spec in cat.list_by_provider(name) {
                                response.models.push(DiscoveredModelInfo {
                                    id: spec.id.clone(),
                                    provider: name.to_string(),
                                    display_name: Some(spec.name.clone()),
                                    context_window: spec.context_window,
                                    max_output_tokens: None,
                                    source: "catalog".to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // Enrich with catalog and context profiles
    for m in &mut response.models {
        if m.context_window.is_none() {
            if let Some(cat) = catalog {
                if let Some(cat_model) = cat.get(Some(&m.provider), &m.id) {
                    m.context_window = cat_model.context_window;
                }
            }
            if m.context_window.is_none() {
                let profile = crate::context::model_context_profile(&m.id);
                m.context_window = Some(profile.context_window);
            }
        }
    }

    // Deduplicate by (provider, id) preferring live > ollama > catalog > fallback
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    let mut deduped: Vec<DiscoveredModelInfo> = Vec::new();
    for m in response.models {
        let key = (m.provider.to_lowercase(), m.id.to_lowercase());
        let priority = match m.source.as_str() {
            "live" => 0,
            "ollama" => 1,
            "catalog" => 2,
            _ => 3,
        };
        if let Some(&existing_idx) = seen.get(&key) {
            let existing_priority = match deduped[existing_idx].source.as_str() {
                "live" => 0,
                "ollama" => 1,
                "catalog" => 2,
                _ => 3,
            };
            if priority < existing_priority {
                deduped[existing_idx] = m;
            }
        } else {
            seen.insert(key, deduped.len());
            deduped.push(m);
        }
    }
    response.models = deduped;

    response
}

/// Cache for model discovery results with TTL.
pub struct ModelDiscoveryCache {
    inner: tokio::sync::RwLock<Option<(std::time::Instant, ModelDiscoveryResponse)>>,
    ttl: std::time::Duration,
}

impl Default for ModelDiscoveryCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelDiscoveryCache {
    pub fn new() -> Self {
        Self {
            inner: tokio::sync::RwLock::new(None),
            ttl: std::time::Duration::from_secs(60),
        }
    }

    pub async fn clear(&self) {
        let mut guard = self.inner.write().await;
        *guard = None;
    }

    /// Return the cached model IDs without triggering discovery.
    pub async fn cached_model_ids(&self) -> Vec<String> {
        let guard = self.inner.read().await;
        match &*guard {
            Some((_, resp)) => resp.models.iter().map(|m| m.id.clone()).collect(),
            None => Vec::new(),
        }
    }

    pub async fn get_or_discover(
        &self,
        eff: &EffectiveRuntimeConfig,
        catalog: Option<&hyperinfer_core::ModelCatalog>,
        force_refresh: bool,
    ) -> ModelDiscoveryResponse {
        let now = std::time::Instant::now();
        let mut guard = self.inner.write().await;

        if !force_refresh {
            if let Some((cached_time, cached_response)) = &*guard {
                if now.duration_since(*cached_time) < self.ttl {
                    let mut response = cached_response.clone();
                    response.cached = true;
                    return response;
                }
            }
        }

        let response = discover_models_detailed(eff, catalog).await;
        *guard = Some((now, response.clone()));
        response
    }
}

/// Format discovered models with 1-based numbering for selection.
pub fn format_discovered_models_numbered(
    models: &[DiscoveredModelInfo],
    active_model: Option<&str>,
) -> String {
    if models.is_empty() {
        return "No models found.".to_string();
    }

    let mut output = String::new();
    let mut by_provider: HashMap<&str, Vec<&DiscoveredModelInfo>> = HashMap::new();
    for m in models {
        by_provider.entry(&m.provider).or_default().push(m);
    }

    let mut providers: Vec<&str> = by_provider.keys().cloned().collect();
    providers.sort();

    let mut idx = 1;
    for provider in providers {
        let provider_models = by_provider.get(provider).unwrap();
        output.push_str(&format!("\n\x1b[1m{}\x1b[0m\n", provider));

        let mut sorted: Vec<&DiscoveredModelInfo> = provider_models.to_vec();
        sorted.sort_by(|a, b| a.id.cmp(&b.id));

        for m in sorted {
            let active_marker = if active_model == Some(&m.id) {
                " *"
            } else {
                ""
            };
            let mut line = format!("  \x1b[36m{}\x1b[0m {}", idx, m.id);

            if let Some(window) = m.context_window {
                line.push_str(&format!("  \x1b[90m({}k ctx)\x1b[0m", window / 1024));
            }

            line.push_str(&format!("  \x1b[90m[{}]\x1b[0m", m.source));
            line.push_str(active_marker);

            output.push_str(&line);
            output.push('\n');
            idx += 1;
        }
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_model(id: &str, provider: &str) -> DiscoveredModel {
        DiscoveredModel {
            id: id.to_string(),
            provider: provider.to_string(),
            display_name: None,
            context_window: None,
            pricing: None,
            modality: Default::default(),
        }
    }

    #[test]
    fn test_filter_by_provider() {
        let models = vec![
            make_model("gpt-4o", "openai"),
            make_model("claude-3-5-sonnet", "anthropic"),
            make_model("gpt-4o-mini", "openai"),
        ];

        let filtered = filter_models(&models, Some("openai"), None);
        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|m| m.provider == "openai"));
    }

    #[test]
    fn test_filter_by_search() {
        let models = vec![
            make_model("gpt-4o", "openai"),
            make_model("claude-3-5-sonnet", "anthropic"),
            make_model("gpt-4o-mini", "openai"),
        ];

        let filtered = filter_models(&models, None, Some("4o"));
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn test_filter_combined() {
        let models = vec![
            make_model("gpt-4o", "openai"),
            make_model("claude-3-5-sonnet", "anthropic"),
            make_model("gpt-4o-mini", "openai"),
        ];

        let filtered = filter_models(&models, Some("openai"), Some("mini"));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "gpt-4o-mini");
    }

    #[test]
    fn test_format_empty() {
        let output = format_model_list(&[]);
        assert_eq!(output, "No models found.");
    }

    #[tokio::test]
    async fn test_discover_endpoint_trailing_v1_and_n_ctx() {
        // Mock server that serves /v1/models with meta.n_ctx
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "data": [
                        {
                            "id": "qwen2.5:7b",
                            "meta": { "n_ctx": 32768 }
                        }
                    ]
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        // URL with trailing /v1 should be normalized
        let url = format!("http://{}:{}", addr.ip(), addr.port());
        let models =
            discover_endpoint_models(&url, None, "local", std::time::Duration::from_secs(2))
                .await
                .unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "qwen2.5:7b");
        assert_eq!(models[0].context_window, Some(32768));
    }

    #[tokio::test]
    async fn test_ollama_tags_fallback() {
        // Mock server: /v1/models returns 404, /api/tags returns models
        let app = axum::Router::new()
            .route(
                "/v1/models",
                axum::routing::get(|| async { (axum::http::StatusCode::NOT_FOUND, "not found") }),
            )
            .route(
                "/api/tags",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({
                        "models": [
                            { "name": "llama3.2:3b" },
                            { "model": "qwen2.5:7b" }
                        ]
                    }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let url = format!("http://{}:{}", addr.ip(), addr.port());
        let models =
            discover_endpoint_models(&url, None, "local", std::time::Duration::from_secs(2))
                .await
                .unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "llama3.2:3b");
        assert_eq!(models[1].id, "qwen2.5:7b");
    }

    #[tokio::test]
    async fn test_discover_models_detailed_enrichment_and_dedup() {
        // Mock local endpoint
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "data": [
                        { "id": "local-model", "context_length": 8192 }
                    ]
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let url = format!("http://{}:{}", addr.ip(), addr.port());

        let effective = EffectiveRuntimeConfig {
            model: None,
            editor_model: None,
            compaction_model: None,
            approval_mode: crate::agent::ApprovalMode::AutoApprove,
            endpoints: vec![crate::config::EffectiveEndpoint {
                name: "local".to_string(),
                base_url: url,
                api_key: None,
                kind: "local".to_string(),
                headers: Default::default(),
                source: "file",
            }],
            default_endpoint: None,
            effort: None,
            credentials: crate::config::HyperCodeCredentials {
                openai_api_key: None,
                anthropic_api_key: None,
                gemini_api_key: None,
                antigravity_api_key: None,
                local_api_key: None,
                gateway_api_key: None,
                custom_api_key: None,
            },
        };

        let response = discover_models_detailed(&effective, None).await;
        assert_eq!(response.models.len(), 1);
        assert_eq!(response.models[0].id, "local-model");
        assert_eq!(response.models[0].provider, "local");
        assert_eq!(response.models[0].context_window, Some(8192));
        assert_eq!(response.models[0].source, "live");
    }

    #[tokio::test]
    async fn test_discover_models_from_config_gateway_and_custom() {
        // Mock gateway endpoint
        let gateway_app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "data": [
                        { "id": "gateway-model-1" },
                        { "id": "gateway-model-2" }
                    ]
                }))
            }),
        );
        let gateway_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway_addr = gateway_listener.local_addr().unwrap();
        let gateway_handle = tokio::spawn(async move {
            axum::serve(gateway_listener, gateway_app).await.unwrap();
        });

        // Mock custom endpoint
        let custom_app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "data": [
                        { "id": "custom-model-1" }
                    ]
                }))
            }),
        );
        let custom_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let custom_addr = custom_listener.local_addr().unwrap();
        let custom_handle = tokio::spawn(async move {
            axum::serve(custom_listener, custom_app).await.unwrap();
        });

        let gateway_url = format!("http://{}:{}", gateway_addr.ip(), gateway_addr.port());
        let custom_url = format!("http://{}:{}", custom_addr.ip(), custom_addr.port());

        let effective = EffectiveRuntimeConfig {
            model: None,
            editor_model: None,
            compaction_model: None,
            approval_mode: crate::agent::ApprovalMode::AutoApprove,
            endpoints: vec![
                crate::config::EffectiveEndpoint {
                    name: "gateway".to_string(),
                    base_url: gateway_url,
                    api_key: Some("test-gateway-key".to_string()),
                    kind: "gateway".to_string(),
                    headers: Default::default(),
                    source: "file",
                },
                crate::config::EffectiveEndpoint {
                    name: "custom".to_string(),
                    base_url: custom_url,
                    api_key: Some("test-custom-key".to_string()),
                    kind: "custom".to_string(),
                    headers: Default::default(),
                    source: "file",
                },
            ],
            default_endpoint: None,
            effort: None,
            credentials: crate::config::HyperCodeCredentials {
                openai_api_key: None,
                anthropic_api_key: None,
                gemini_api_key: None,
                antigravity_api_key: None,
                local_api_key: None,
                gateway_api_key: None,
                custom_api_key: None,
            },
        };

        let models = discover_models_from_config(&effective).await.unwrap();

        // Should discover 3 models: 2 from gateway, 1 from custom
        assert_eq!(models.len(), 3);

        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"gateway-model-1"));
        assert!(ids.contains(&"gateway-model-2"));
        assert!(ids.contains(&"custom-model-1"));

        // Verify providers are labeled correctly
        for model in &models {
            if model.id == "gateway-model-1" || model.id == "gateway-model-2" {
                assert_eq!(model.provider, "gateway");
            } else if model.id == "custom-model-1" {
                assert_eq!(model.provider, "custom");
            }
        }

        // Abort mock servers to prevent test hang
        gateway_handle.abort();
        custom_handle.abort();
    }
}
