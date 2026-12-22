//! Dynamic Model Catalog & Provider Discovery routes (HYP-77).
//!
//! Exposes:
//! - `GET /v1/models` — OpenAI-compatible model listing backed by live `ModelCatalog`
//! - `GET /v1/admin/catalog` — Full model specs (context windows, live pricing, capabilities)
//! - `POST /v1/admin/catalog/refresh` — Force-refresh live catalog from `models.dev` / custom URL
//! - `POST /v1/admin/catalog/discover` — Query a provider's live `list_models()` endpoint

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use hyperinfer_providers::{anthropic, gemini, LlmProvider};

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use hyperinfer_core::{
    default_cache_path, Database, DbError, DiscoveredModel, ModelAccessGrant, ModelCatalog,
    ModelPricing, ModelSpec, ProviderInstance, DEFAULT_CACHE_TTL_SECS, DEFAULT_CATALOG_URL,
};

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::auth::{extract_bearer_token, extract_cookie_token, validate_auth_token, RequireAdmin};
use crate::proxy::validate_api_key;

/// Resolves a saved provider instance by id (wired from `AppState.db` in
/// `build_router` so discovery can use the saved credential server-side).
pub type ProviderInstanceResolver = Arc<
    dyn Fn(
            String,
        )
            -> Pin<Box<dyn Future<Output = Result<Option<ProviderInstance>, DbError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone, Default)]
pub struct CatalogState {
    pub catalog: Arc<RwLock<ModelCatalog>>,
    pub provider_resolver: Option<ProviderInstanceResolver>,
}

impl CatalogState {
    pub fn new() -> Self {
        Self {
            catalog: Arc::new(RwLock::new(ModelCatalog::new())),
            provider_resolver: None,
        }
    }

    pub fn with_catalog(catalog: ModelCatalog) -> Self {
        Self {
            catalog: Arc::new(RwLock::new(catalog)),
            provider_resolver: None,
        }
    }

    pub fn with_provider_resolver(mut self, resolver: ProviderInstanceResolver) -> Self {
        self.provider_resolver = Some(resolver);
        self
    }

    /// Spawn a non-blocking background task to warm the catalog from disk cache or `models.dev`.
    pub fn spawn_background_load(&self) {
        let catalog_arc = self.catalog.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let cache = default_cache_path();
                let loaded = ModelCatalog::load_or_fetch(
                    cache.as_deref(),
                    Duration::from_secs(DEFAULT_CACHE_TTL_SECS),
                )
                .await;
                if !loaded.is_empty() {
                    *catalog_arc.write().await = loaded;
                }
            });
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CatalogQuery {
    pub provider: Option<String>,
    pub q: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CatalogResponse {
    pub source: String,
    pub updated_at_secs: u64,
    pub count: usize,
    pub models: Vec<ModelSpec>,
}

#[derive(Debug, Deserialize)]
pub struct DiscoverModelsRequest {
    pub provider: String,
    /// Optional env-var reference like `$OPENAI_API_KEY` or `env:OPENAI_API_KEY`.
    pub api_key_ref: Option<String>,
    /// Optional custom base URL (validated against SSRF).
    pub base_url: Option<String>,
    /// Discover against a saved provider instance: the server resolves
    /// base_url, credential, and headers from the providers row, so the
    /// caller never needs the write-only key. Overrides `base_url`/`api_key_ref`.
    #[serde(default)]
    pub provider_instance_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EnrichedDiscoveredModel {
    #[serde(flatten)]
    pub discovered: DiscoveredModel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_spec: Option<ModelSpec>,
    pub source: String,
    pub is_local: bool,
    pub tokenizer_supported: bool,
    pub tokenizer_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokenizer_endpoint: Option<String>,
}

#[derive(Clone)]
pub struct ModelsRouteState<D> {
    pub db: D,
    pub catalog: CatalogState,
    pub jwt_secret: Arc<String>,
}

/// `GET /v1/models` — OpenAI-compatible model listing with visibility filtering.
pub async fn list_openai_models<D: Database>(
    State(state): State<ModelsRouteState<D>>,
    headers: axum::http::HeaderMap,
    Query(query): Query<CatalogQuery>,
) -> impl IntoResponse {
    // Resolve caller identity: API key → JWT → Anonymous
    let caller = resolve_caller(&state, &headers).await;

    // Load gateway models and grants
    let gateway_models = match state.db.list_gateway_models().await {
        Ok(list) => list,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to list gateway models",
            )
                .into_response()
        }
    };

    let grants = match state.db.list_all_model_access_grants().await {
        Ok(list) => list,
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to list grants").into_response()
        }
    };

    // Load active deployments
    let deployments = match state.db.list_deployments("", Some(true)).await {
        Ok(list) => list,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to list active models",
            )
                .into_response()
        }
    };

    let provider_filter = query
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let catalog = state.catalog.catalog.read().await;
    let mut seen = HashSet::new();
    let mut data: Vec<serde_json::Value> = Vec::new();

    // Emit visible active GatewayModels and their aliases
    for gm in &gateway_models {
        if !gm.is_active {
            continue;
        }

        // Check visibility
        let visible = match gm.visibility.as_str() {
            "public" => is_allowed_by_key(&caller, &[gm.name.as_str(), gm.target_model.as_str()]),
            "restricted" => {
                is_granted(&grants, gm.id.as_str(), &caller)
                    && is_allowed_by_key(&caller, &[gm.name.as_str(), gm.target_model.as_str()])
            }
            _ => true,
        };

        if !visible {
            continue;
        }

        // Emit the main model
        if let Some(pf) = provider_filter {
            if !gm.provider.eq_ignore_ascii_case(pf) {
                continue;
            }
        }
        let dedup_key = (gm.provider.to_lowercase(), gm.name.clone());
        if !seen.insert(dedup_key) {
            continue;
        }

        let spec = catalog.get(Some(&gm.provider), &gm.target_model);
        let pricing = spec.and_then(|s| s.pricing.clone());

        data.push(serde_json::json!({
            "id": gm.name,
            "object": "model",
            "owned_by": gm.provider,
            "context_window": spec.and_then(|s| s.context_window),
            "pricing": pricing,
            "visibility": gm.visibility,
            "target_model": gm.target_model,
            "is_alias": false,
            "modality": spec.map(|s| s.modality).unwrap_or_default(),
        }));

        // Emit aliases
        for alias in &gm.aliases {
            if let Some(pf) = provider_filter {
                if !gm.provider.eq_ignore_ascii_case(pf) {
                    continue;
                }
            }
            let alias_dedup_key = (gm.provider.to_lowercase(), alias.clone());
            if !seen.insert(alias_dedup_key) {
                continue;
            }

            data.push(serde_json::json!({
                "id": alias,
                "object": "model",
                "owned_by": gm.provider,
                "context_window": spec.and_then(|s| s.context_window),
                "pricing": pricing,
                "visibility": gm.visibility,
                "target_model": gm.target_model,
                "is_alias": true,
                "modality": spec.map(|s| s.modality).unwrap_or_default(),
            }));
        }
    }

    // Emit unmanaged active deployments not shadowed by restricted/inactive gateway models
    for d in deployments {
        if let Some(pf) = provider_filter {
            if !d.provider.eq_ignore_ascii_case(pf) {
                continue;
            }
        }

        // Check if shadowed by a gateway model
        let shadowed = gateway_models.iter().any(|gm| {
            gm.target_model == d.model
                && gm.provider.eq_ignore_ascii_case(&d.provider)
                && (!gm.is_active || gm.visibility == "restricted")
        });

        if shadowed {
            continue;
        }

        // Check API key model restrictions for unmanaged deployments
        if !is_allowed_by_key(&caller, &[d.model.as_str()]) {
            continue;
        }

        let dedup_key = (d.provider.to_lowercase(), d.model.clone());
        if !seen.insert(dedup_key) {
            continue;
        }

        let spec = catalog.get(Some(&d.provider), &d.model);
        let pricing = match (d.cost_per_1k_input_tokens, d.cost_per_1k_output_tokens) {
            (Some(inp), Some(out)) => Some(ModelPricing {
                input_per_1m_usd: inp * 1000.0,
                output_per_1m_usd: out * 1000.0,
                cache_read_per_1m_usd: spec
                    .and_then(|s| s.pricing.as_ref())
                    .and_then(|p| p.cache_read_per_1m_usd),
                cache_write_per_1m_usd: spec
                    .and_then(|s| s.pricing.as_ref())
                    .and_then(|p| p.cache_write_per_1m_usd),
                reasoning_per_1m_usd: spec
                    .and_then(|s| s.pricing.as_ref())
                    .and_then(|p| p.reasoning_per_1m_usd),
            }),
            _ => spec.and_then(|s| s.pricing.clone()),
        };

        data.push(serde_json::json!({
            "id": d.model,
            "object": "model",
            "owned_by": d.provider,
            "context_window": spec.and_then(|s| s.context_window),
            "pricing": pricing,
            "modality": spec.map(|s| s.modality).unwrap_or_default(),
        }));
    }

    Json(serde_json::json!({
        "object": "list",
        "data": data,
    }))
    .into_response()
}

/// Resolve caller identity from headers.
pub(crate) async fn resolve_caller<D: Database>(
    state: &ModelsRouteState<D>,
    headers: &axum::http::HeaderMap,
) -> CallerIdentity {
    // Try API key first
    if let Some(api_key) = extract_bearer_token(headers) {
        if let Ok(auth) = validate_api_key(&state.db, &api_key).await {
            return CallerIdentity::ApiKey {
                team_id: auth.team_id,
                api_key_id: auth.api_key_id,
                user_id: if auth.user_id.is_empty() {
                    None
                } else {
                    Some(auth.user_id)
                },
                allowed_models: auth.allowed_models,
            };
        }
    }

    // Try JWT
    if let Some(token) = extract_bearer_token(headers).or_else(|| extract_cookie_token(headers)) {
        if let Ok(claims) = validate_auth_token(&token, &state.jwt_secret) {
            return CallerIdentity::User {
                user_id: claims.sub,
                team_id: claims.team_id,
                role: claims.role,
            };
        }
    }

    CallerIdentity::Anonymous
}

pub(crate) enum CallerIdentity {
    Anonymous,
    ApiKey {
        team_id: String,
        api_key_id: String,
        user_id: Option<String>,
        allowed_models: Option<Vec<String>>,
    },
    User {
        user_id: String,
        team_id: String,
        role: String,
    },
}

fn is_granted(grants: &[ModelAccessGrant], model_id: &str, caller: &CallerIdentity) -> bool {
    match caller {
        CallerIdentity::Anonymous => false,
        CallerIdentity::ApiKey {
            team_id,
            api_key_id,
            user_id,
            ..
        } => grants.iter().any(|g| {
            g.model_id == model_id
                && ((g.principal_type == "team" && g.principal_id == *team_id)
                    || (g.principal_type == "api_key" && g.principal_id == *api_key_id)
                    || (g.principal_type == "user"
                        && user_id.as_deref() == Some(g.principal_id.as_str())))
        }),
        CallerIdentity::User {
            user_id,
            team_id,
            role,
        } => {
            if *role == "admin" {
                return true;
            }
            grants.iter().any(|g| {
                g.model_id == model_id
                    && ((g.principal_type == "team" && g.principal_id == *team_id)
                        || (g.principal_type == "user" && g.principal_id == *user_id))
            })
        }
    }
}

fn is_allowed_by_key(caller: &CallerIdentity, candidates: &[&str]) -> bool {
    match caller {
        CallerIdentity::ApiKey { allowed_models, .. } => {
            if let Some(ref list) = allowed_models {
                if !list.is_empty() {
                    return candidates.iter().any(|c| list.contains(&c.to_string()));
                }
            }
            true
        }
        _ => true,
    }
}

/// `GET /v1/admin/catalog` — Admin model catalog with optional provider/search filter.
pub async fn get_admin_catalog(
    State(state): State<CatalogState>,
    _admin: RequireAdmin,
    Query(query): Query<CatalogQuery>,
) -> impl IntoResponse {
    let catalog = state.catalog.read().await;
    let mut models: Vec<ModelSpec> = match query.provider.as_deref() {
        Some(p) if !p.trim().is_empty() => {
            catalog.list_by_provider(p).into_iter().cloned().collect()
        }
        _ => catalog.all_models().into_iter().cloned().collect(),
    };

    if let Some(q) = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let q_lower = q.to_lowercase();
        models.retain(|m| {
            m.id.to_lowercase().contains(&q_lower)
                || m.name.to_lowercase().contains(&q_lower)
                || m.provider.to_lowercase().contains(&q_lower)
        });
    }

    let count = models.len();
    Json(CatalogResponse {
        source: catalog.source.clone(),
        updated_at_secs: catalog.updated_at_secs,
        count,
        models,
    })
}

/// `POST /v1/admin/catalog/refresh` — Force-fetch latest catalog from `models.dev` or `HYPERINFER_CATALOG_URL`.
pub async fn refresh_admin_catalog(
    State(state): State<CatalogState>,
    _admin: RequireAdmin,
) -> impl IntoResponse {
    let url = std::env::var("HYPERINFER_CATALOG_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CATALOG_URL.to_string());

    let fetched = if url.starts_with("http://") || url.starts_with("https://") {
        ModelCatalog::fetch_from_url(&url).await
    } else {
        tokio::fs::read_to_string(&url)
            .await
            .map_err(|e| format!("Failed to read local catalog '{url}': {e}"))
            .and_then(|raw| ModelCatalog::from_json_auto(&raw))
    };

    match fetched {
        Ok(cat) => {
            if let Some(path) = default_cache_path() {
                if let Some(parent) = path.parent() {
                    let _ = tokio::fs::create_dir_all(parent).await;
                }
                if let Ok(serialized) = serde_json::to_string(&cat) {
                    let _ = tokio::fs::write(path, serialized).await;
                }
            }
            let count = cat.len();
            let source = cat.source.clone();
            let updated_at_secs = cat.updated_at_secs;
            *state.catalog.write().await = cat;
            Json(serde_json::json!({
                "status": "refreshed",
                "source": source,
                "updated_at_secs": updated_at_secs,
                "count": count,
            }))
            .into_response()
        }
        Err(err) => (StatusCode::BAD_GATEWAY, err).into_response(),
    }
}

fn resolve_env_key(provider: &str, api_key_ref: Option<&str>) -> Option<String> {
    if let Some(raw) = api_key_ref.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(var) = raw.strip_prefix('$').or_else(|| raw.strip_prefix("env:")) {
            return std::env::var(var).ok().filter(|v| !v.trim().is_empty());
        }
        return Some(raw.to_string());
    }

    let default_env = match provider.to_lowercase().as_str() {
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "gemini" | "google" => "GEMINI_API_KEY",
        _ => return None,
    };
    std::env::var(default_env)
        .ok()
        .filter(|v| !v.trim().is_empty())
}

async fn discover_anthropic_models(
    api_key: Option<&str>,
    base_url: &str,
    extra_headers: &[(String, String)],
) -> Result<super::discovery::LocalDiscoveryResult, (axum::http::StatusCode, String)> {
    let provider = if base_url != "https://api.anthropic.com" || !extra_headers.is_empty() {
        anthropic::AnthropicProvider::with_base_url_and_headers(base_url, extra_headers.to_vec())
    } else {
        anthropic::AnthropicProvider::new()
    }
    .map_err(|e| {
        (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to build Anthropic provider: {e}"),
        )
    })?;

    let key = api_key.unwrap_or("");
    let models = provider.list_models(key).await.map_err(|e| {
        (
            axum::http::StatusCode::BAD_GATEWAY,
            format!("Anthropic list_models failed: {e}"),
        )
    })?;

    Ok(super::discovery::LocalDiscoveryResult {
        provider: "anthropic".to_string(),
        base_url: base_url.to_string(),
        models,
        tokenizer_supported: true,
        tokenizer_endpoint: None,
    })
}

async fn discover_gemini_models(
    api_key: Option<&str>,
    base_url: &str,
    extra_headers: &[(String, String)],
) -> Result<super::discovery::LocalDiscoveryResult, (axum::http::StatusCode, String)> {
    let provider =
        if base_url != "https://generativelanguage.googleapis.com" || !extra_headers.is_empty() {
            gemini::GeminiProvider::with_base_url_and_headers(base_url, extra_headers.to_vec())
        } else {
            gemini::GeminiProvider::new()
        }
        .map_err(|e| {
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to build Gemini provider: {e}"),
            )
        })?;

    let key = api_key.unwrap_or("");
    let models = provider.list_models(key).await.map_err(|e| {
        (
            axum::http::StatusCode::BAD_GATEWAY,
            format!("Gemini list_models failed: {e}"),
        )
    })?;

    Ok(super::discovery::LocalDiscoveryResult {
        provider: "gemini".to_string(),
        base_url: base_url.to_string(),
        models,
        tokenizer_supported: true,
        tokenizer_endpoint: None,
    })
}

/// `POST /v1/admin/catalog/discover` — Query a provider's live `list_models()` endpoint and enrich with catalog pricing.
pub async fn discover_provider_models(
    State(state): State<CatalogState>,
    _admin: RequireAdmin,
    Json(req): Json<DiscoverModelsRequest>,
) -> impl IntoResponse {
    // Saved-instance resolution: the providers row is the single source
    // for base_url, credential, and headers — the browser never holds the
    // (write-only) key.
    let resolved_instance: Option<ProviderInstance> = match &req.provider_instance_id {
        Some(id) => {
            let resolver = match &state.provider_resolver {
                Some(r) => r.clone(),
                None => {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "provider instance resolution is unavailable",
                    )
                        .into_response()
                }
            };
            match resolver(id.clone()).await {
                Ok(Some(instance)) => {
                    if !instance.is_active {
                        return (StatusCode::BAD_REQUEST, "provider instance is inactive")
                            .into_response();
                    }
                    Some(instance)
                }
                Ok(None) => {
                    return (StatusCode::NOT_FOUND, "provider instance not found").into_response()
                }
                Err(DbError::InvalidUuid) => {
                    return (StatusCode::BAD_REQUEST, "invalid provider instance id")
                        .into_response()
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        instance_id = %id,
                        "provider instance lookup failed"
                    );
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        "provider instance lookup failed",
                    )
                        .into_response();
                }
            }
        }
        None => None,
    };

    let provider_name = match &resolved_instance {
        Some(instance) => instance
            .preset_id
            .clone()
            .unwrap_or_else(|| instance.name.clone())
            .trim()
            .to_lowercase(),
        None => req.provider.trim().to_lowercase(),
    };

    // Look up provider preset for defaults. A saved instance without a
    // preset (e.g. a custom local server) derives its defaults from its
    // kind instead: local instances are keyless and zero-cost, and a
    // preset-less instance generally must not be blocked upfront for a
    // missing key — if the upstream needs one it will say so.
    let preset = super::provider_presets::find_provider_preset(&provider_name);
    let (is_local, api_key_required) = match (&preset, &resolved_instance) {
        (Some(p), _) => (p.is_local, p.api_key_required),
        (None, Some(instance)) => (instance.kind == "local", false),
        (None, None) => (false, true),
    };

    // Resolve API key (optional for local providers)
    let api_key = match &resolved_instance {
        Some(instance) => resolve_env_key(&provider_name, instance.api_key_ref.as_deref()),
        None => resolve_env_key(&provider_name, req.api_key_ref.as_deref()),
    };
    if api_key_required && api_key.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            "No API key available for provider (set provider env var or pass api_key_ref)",
        )
            .into_response();
    }

    // Extra headers from the saved instance (OpenAI-compatible path only).
    let extra_headers: Vec<(String, String)> = match &resolved_instance {
        Some(instance) => crate::proxy::headers_json_to_vec(&instance.headers),
        None => Vec::new(),
    };

    // Determine base URL (saved instance wins over the request's)
    let base_url = if let Some(instance) = &resolved_instance {
        instance.base_url.clone()
    } else {
        match req.base_url.clone() {
            Some(url) => url,
            None => {
                if let Some(p) = &preset {
                    if !p.default_base_url.is_empty() {
                        p.default_base_url.clone()
                    } else {
                        return (
                            StatusCode::BAD_REQUEST,
                            "base_url required for openai-compatible provider",
                        )
                            .into_response();
                    }
                } else {
                    return (
                        StatusCode::BAD_REQUEST,
                        "base_url required for unknown provider",
                    )
                        .into_response();
                }
            }
        }
    };

    let allow_localhost = super::discovery::discovery_allow_localhost();

    // Validate base_url
    if let Err(e) = crate::proxy::validate_base_url(&base_url, allow_localhost) {
        if crate::proxy::is_localhost_url(&base_url) && !allow_localhost {
            return (
                StatusCode::BAD_REQUEST,
                "Localhost upstreams are blocked by default. Set ALLOW_LOCALHOST_UPSTREAMS=true to allow local provider discovery.",
            )
                .into_response();
        }
        return (
            StatusCode::BAD_REQUEST,
            format!("Invalid or blocked base_url: {e}"),
        )
            .into_response();
    }

    // Perform discovery
    let discovery_result = if provider_name == "anthropic" {
        match discover_anthropic_models(api_key.as_deref(), &base_url, &extra_headers).await {
            Ok(result) => result,
            Err((status, msg)) => return (status, msg).into_response(),
        }
    } else if provider_name == "gemini" || provider_name == "google" {
        match discover_gemini_models(api_key.as_deref(), &base_url, &extra_headers).await {
            Ok(result) => result,
            Err((status, msg)) => return (status, msg).into_response(),
        }
    } else {
        match super::discovery::discover_local_or_compatible(
            &provider_name,
            &base_url,
            api_key.as_deref(),
            allow_localhost,
            &extra_headers,
        )
        .await
        {
            Ok(result) => result,
            Err((status, msg)) => return (status, msg).into_response(),
        }
    };

    // Merge discovered models into catalog
    let mut catalog = state.catalog.write().await;
    let mut enriched = Vec::new();

    for model in discovery_result.models {
        let source = format!("discovered:{}", provider_name);
        let tokenizer_source = if discovery_result.tokenizer_supported {
            "provider".to_string()
        } else {
            "openai".to_string()
        };

        // Check if already in catalog
        let existing = catalog.get(Some(&model.provider), &model.id).cloned();

        // Create ModelSpec for discovered model
        let spec = ModelSpec {
            id: model.id.clone(),
            name: model.id.clone(),
            provider: model.provider.clone(),
            context_window: model.context_window,
            max_output_tokens: None,
            pricing: if is_local && existing.is_none() {
                Some(ModelPricing {
                    input_per_1m_usd: 0.0,
                    output_per_1m_usd: 0.0,
                    cache_read_per_1m_usd: Some(0.0),
                    cache_write_per_1m_usd: Some(0.0),
                    reasoning_per_1m_usd: Some(0.0),
                })
            } else {
                existing
                    .as_ref()
                    .map(|s| s.pricing.clone())
                    .unwrap_or_default()
            },
            reasoning: false,
            tool_call: false,
            source: source.clone(),
            modality: Default::default(),
        };

        // Upsert into catalog
        catalog.insert(spec.clone());

        enriched.push(EnrichedDiscoveredModel {
            discovered: model,
            catalog_spec: Some(spec),
            source,
            is_local,
            tokenizer_supported: discovery_result.tokenizer_supported,
            tokenizer_source,
            tokenizer_endpoint: discovery_result.tokenizer_endpoint.clone(),
        });
    }

    Json(enriched).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{auth_middleware, create_auth_token};
    use crate::standalone::InMemoryDb;
    use axum::{middleware, routing::get, Router};
    use axum_test::TestServer;
    use hyperinfer_core::{CreateDeploymentRequest, User};

    #[tokio::test]
    async fn test_catalog_routes_filter_and_return_openai_list() {
        let raw = r#"{
            "openai": {
                "models": {
                    "gpt-6": {
                        "id": "gpt-6",
                        "name": "GPT-6",
                        "limit": { "context": 1000000, "output": 128000 },
                        "cost": { "input": 5.0, "output": 25.0 }
                    }
                }
            },
            "anthropic": {
                "models": {
                    "claude-fable-5": {
                        "id": "claude-fable-5",
                        "name": "Claude Fable 5",
                        "limit": { "context": 1000000, "output": 128000 },
                        "cost": { "input": 10.0, "output": 50.0 }
                    }
                }
            }
        }"#;
        let catalog = ModelCatalog::from_models_dev_json(raw).unwrap();
        let state = CatalogState::with_catalog(catalog);
        let db = InMemoryDb::new();
        db.create_deployment(CreateDeploymentRequest {
            name: "openai-gpt6".to_string(),
            provider: "openai".to_string(),
            model: "gpt-6".to_string(),
            api_key_ref: Some("sk-test".to_string()),
            provider_instance_id: None,
            base_url: "https://api.openai.com/v1".to_string(),
            is_active: true,
            weight: 1,
            priority: 1,
            max_tpm: None,
            max_rpm: None,
            cost_per_1k_input_tokens: None,
            cost_per_1k_output_tokens: None,
            metadata: None,
            sort_order: Some(0),
        })
        .await
        .unwrap();
        db.create_deployment(CreateDeploymentRequest {
            name: "local-qwen".to_string(),
            provider: "openai".to_string(),
            model: "qwen3-local-gguf".to_string(),
            api_key_ref: Some("local".to_string()),
            provider_instance_id: None,
            base_url: "http://127.0.0.1:9931".to_string(),
            is_active: true,
            weight: 1,
            priority: 2,
            max_tpm: None,
            max_rpm: None,
            cost_per_1k_input_tokens: None,
            cost_per_1k_output_tokens: None,
            metadata: None,
            sort_order: Some(0),
        })
        .await
        .unwrap();
        db.create_deployment(CreateDeploymentRequest {
            name: "inactive-claude".to_string(),
            provider: "anthropic".to_string(),
            model: "claude-fable-5".to_string(),
            api_key_ref: Some("sk-ant".to_string()),
            provider_instance_id: None,
            base_url: "https://api.anthropic.com".to_string(),
            is_active: false,
            weight: 1,
            priority: 1,
            max_tpm: None,
            max_rpm: None,
            cost_per_1k_input_tokens: None,
            cost_per_1k_output_tokens: None,
            metadata: None,
            sort_order: Some(0),
        })
        .await
        .unwrap();

        let secret = "catalog-test-secret";

        let public_router = Router::new()
            .route("/v1/models", get(list_openai_models::<InMemoryDb>))
            .with_state(ModelsRouteState {
                db,
                catalog: state.clone(),
                jwt_secret: Arc::new("test-secret".to_string()),
            });
        let admin_router = Router::new()
            .route("/v1/admin/catalog", get(get_admin_catalog))
            .layer(middleware::from_fn_with_state(
                Arc::new(secret.to_string()),
                auth_middleware,
            ))
            .with_state(state);

        let server = TestServer::new(public_router.merge(admin_router));

        // OpenAI-compatible /v1/models only lists active deployments (including custom models),
        // enriched with catalog specs when available.
        let models_resp = server.get("/v1/models").await;
        models_resp.assert_status_ok();
        let body: serde_json::Value = models_resp.json();
        assert_eq!(body["object"], "list");
        let items = body["data"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["id"], "gpt-6");
        assert_eq!(items[0]["context_window"], 1000000);
        assert_eq!(items[1]["id"], "qwen3-local-gguf");

        // Admin catalog still returns full upstream catalog with provider filter
        let admin_user = User {
            id: "u1".to_string(),
            team_id: "t1".to_string(),
            email: "admin@test.local".to_string(),
            role: "admin".to_string(),
            password_hash: None,
            created_at: chrono::Utc::now(),
        };
        let token = create_auth_token(&admin_user, secret, 3600).unwrap();

        let admin_resp = server
            .get("/v1/admin/catalog?provider=anthropic")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        admin_resp.assert_status_ok();
        let admin_body: serde_json::Value = admin_resp.json();
        assert_eq!(admin_body["count"], 1);
        assert_eq!(admin_body["models"][0]["id"], "claude-fable-5");
    }
}
