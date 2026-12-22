use futures::Stream;
use hyperinfer_core::{
    ChatChunk, ChatRequest, ChatResponse, ConfigStore, Database, EmbeddingRequest,
    EmbeddingResponse, HyperInferError, Provider,
};
use hyperinfer_providers::{
    anthropic::AnthropicProvider, gemini::GeminiProvider, openai::OpenAiProvider, LlmProvider,
    ProviderRegistry,
};
use hyperinfer_router::{
    deployment::Deployment as RouterDeployment,
    engine::{GlobalLimits, RouterEngine},
    error::RoutingError,
    state::redis_state::{RedisConfig, RedisRoutingState},
    strategy::{
        cost_based::CostBased, latency_based::LatencyBased, least_busy::LeastBusy,
        usage_based::UsageBased, weighted_shuffle::WeightedShuffle, DeploymentMetrics,
        RecordFailureResult, RoutingContext, RoutingState,
    },
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use tracing::warn;

static HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .dns_resolver(Arc::new(crate::safe_resolver::SafeResolver))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(10))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .expect("Failed to build secure reqwest HTTP client")
});

/// HTTP client that allows loopback addresses while blocking all other private,
/// link-local, and metadata IP ranges. Used when `ALLOW_LOCALHOST_UPSTREAMS` is enabled.
static LOCALHOST_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .dns_resolver(Arc::new(crate::safe_resolver::LocalhostSafeResolver))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(10))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()
        .expect("Failed to build localhost-allowing reqwest HTTP client")
});

/// Check if a URL points to localhost or loopback addresses.
pub fn is_localhost_url(url: &str) -> bool {
    match url::Url::parse(url) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or("");
            // Strip IPv6 brackets so [::1] is recognized
            let host_clean = host
                .strip_prefix('[')
                .unwrap_or(host)
                .strip_suffix(']')
                .unwrap_or(host);
            let host_lower = host_clean.to_lowercase();
            host_lower == "localhost"
                || host_lower.ends_with(".localhost")
                || host_clean == "127.0.0.1"
                || host_clean == "::1"
        }
        Err(_) => false,
    }
}

fn parse_allow_localhost_env(value: Option<&str>) -> bool {
    value
        .map(|v| {
            let normalized = v.trim();
            normalized.eq_ignore_ascii_case("true") || normalized == "1"
        })
        .unwrap_or(false)
}

/// Check whether `ALLOW_LOCALHOST_UPSTREAMS` is explicitly enabled (`true` or `1`).
/// Defaults to `false` to preserve SSRF protection in multi-tenant production deployments.
pub fn allow_localhost_upstreams() -> bool {
    let value = std::env::var("ALLOW_LOCALHOST_UPSTREAMS").ok();
    parse_allow_localhost_env(value.as_deref())
}

pub struct ProxyAuth {
    pub team_id: String,
    pub api_key_id: String,
    pub user_id: String,
    pub budget_cents: Option<i64>,
    pub spent_cents: i64,
    pub allowed_models: Option<Vec<String>>,
    pub rpm_limit: Option<i32>,
    pub tpm_limit: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct ResolvedModelAccess {
    pub requested_model: String,
    pub target_model: String,
    pub provider: Option<String>,
    pub deployment_ids: Vec<String>,
}

pub async fn resolve_and_authorize_model<D: Database>(
    db: &D,
    requested_model: &str,
    auth: &ProxyAuth,
) -> Result<ResolvedModelAccess, (u16, String)> {
    // Step 1: Look up gateway model by name or alias
    match db
        .find_gateway_model_by_name_or_alias(requested_model)
        .await
    {
        Ok(Some(gw)) => {
            // Step 2: Gateway model found
            if !gw.is_active {
                return Err((403, format!("Model '{}' is inactive", requested_model)));
            }

            // Check visibility and grants
            if gw.visibility == "restricted" {
                let grants = db
                    .list_model_access_grants(&gw.id)
                    .await
                    .unwrap_or_default();
                let has_access = grants.iter().any(|g| {
                    (g.principal_type == "team" && g.principal_id == auth.team_id)
                        || (g.principal_type == "user"
                            && !auth.user_id.is_empty()
                            && g.principal_id == auth.user_id)
                        || (g.principal_type == "api_key" && g.principal_id == auth.api_key_id)
                });
                if !has_access {
                    return Err((403, format!("Access denied to model '{}'", requested_model)));
                }
            }

            // Check per-key allowlist
            if let Some(ref models) = auth.allowed_models {
                if !models.is_empty() {
                    let allowed = models.contains(&requested_model.to_string())
                        || models.contains(&gw.name)
                        || models.contains(&gw.target_model);
                    if !allowed {
                        return Err((
                            403,
                            format!(
                                "Model '{}' is not allowed for this API key",
                                requested_model
                            ),
                        ));
                    }
                }
            }

            // Check budget
            if let Some(budget) = auth.budget_cents {
                if auth.spent_cents >= budget {
                    return Err((402, "API key budget exceeded".to_string()));
                }
            }

            Ok(ResolvedModelAccess {
                requested_model: requested_model.to_string(),
                target_model: gw.target_model,
                provider: Some(gw.provider),
                deployment_ids: gw.deployment_ids,
            })
        }
        Ok(None) => {
            // Step 3: No gateway model found, fall back to legacy model aliases
            let aliases = db
                .list_model_aliases(&auth.team_id)
                .await
                .unwrap_or_default();
            let alias_match = aliases.iter().find(|a| a.alias == requested_model);

            let (target_model, provider) = if let Some(alias) = alias_match {
                (alias.target_model.clone(), Some(alias.provider.clone()))
            } else {
                (requested_model.to_string(), None)
            };

            // Check per-key allowlist
            if let Some(ref models) = auth.allowed_models {
                if !models.is_empty() {
                    let allowed = models.contains(&requested_model.to_string())
                        || models.contains(&target_model);
                    if !allowed {
                        return Err((
                            403,
                            format!(
                                "Model '{}' is not allowed for this API key",
                                requested_model
                            ),
                        ));
                    }
                }
            }

            // Check budget
            if let Some(budget) = auth.budget_cents {
                if auth.spent_cents >= budget {
                    return Err((402, "API key budget exceeded".to_string()));
                }
            }

            Ok(ResolvedModelAccess {
                requested_model: requested_model.to_string(),
                target_model,
                provider,
                deployment_ids: vec![],
            })
        }
        Err(e) => Err((500, format!("Database error: {}", e))),
    }
}

pub struct NoopState;

#[async_trait::async_trait]
impl RoutingState for NoopState {
    async fn get_metrics(&self, _deployment_id: &str) -> Result<DeploymentMetrics, RoutingError> {
        Ok(DeploymentMetrics::default())
    }

    async fn get_all_metrics(
        &self,
        _ids: &[&str],
    ) -> Result<HashMap<String, DeploymentMetrics>, RoutingError> {
        Ok(HashMap::new())
    }

    async fn is_cooled_down(&self, _deployment_id: &str) -> Result<bool, RoutingError> {
        Ok(false)
    }

    async fn record_request_start(&self, _deployment_id: &str) -> Result<(), RoutingError> {
        Ok(())
    }

    async fn record_request_success(
        &self,
        _deployment_id: &str,
        _latency_ms: f64,
        _tokens: u64,
    ) -> Result<(), RoutingError> {
        Ok(())
    }

    async fn record_request_failure(
        &self,
        _deployment_id: &str,
    ) -> Result<RecordFailureResult, RoutingError> {
        Ok(RecordFailureResult {
            failure_count: 0,
            cooldown_triggered: false,
        })
    }
}

pub async fn validate_api_key<D: Database>(db: &D, api_key: &str) -> Result<ProxyAuth, u16> {
    if api_key.is_empty() {
        return Err(401);
    }

    let key_hash = {
        let mut hasher = Sha256::new();
        hasher.update(api_key.as_bytes());
        hex::encode(hasher.finalize())
    };

    match db.get_api_key_by_hash(&key_hash).await {
        Ok(Some(key)) => {
            if !key.is_active {
                return Err(401);
            }
            if let Some(exp) = key.expires_at {
                if exp <= chrono::Utc::now() {
                    return Err(401);
                }
            }
            Ok(ProxyAuth {
                team_id: key.team_id,
                api_key_id: key.id,
                user_id: key.user_id,
                budget_cents: key.budget_cents,
                spent_cents: key.spent_cents,
                allowed_models: key.allowed_models,
                rpm_limit: key.rpm_limit,
                tpm_limit: key.tpm_limit,
            })
        }
        Ok(None) => Err(401),
        Err(_) => Err(500),
    }
}

impl ProxyAuth {
    pub fn check_request_allowed(&self, model: &str) -> Result<(), (u16, String)> {
        if let Some(ref models) = self.allowed_models {
            if !models.is_empty() && !models.iter().any(|m| m == model) {
                return Err((
                    403,
                    format!("Model '{}' is not allowed for this API key", model),
                ));
            }
        }
        if let Some(cap) = self.budget_cents {
            if self.spent_cents >= cap {
                return Err((402, "API key budget exceeded".to_string()));
            }
        }
        Ok(())
    }
}

pub(crate) fn validate_base_url(url: &str, allow_localhost: bool) -> Result<(), u16> {
    let parsed = url::Url::parse(url).map_err(|_| 400u16)?;

    // Scheme check first: reject non-HTTP(S) regardless of host
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err(400);
    }

    let host = parsed.host_str().ok_or(400u16)?;

    // Reject localhost (case-insensitive) unless explicitly allowed
    let host_lower = host.to_lowercase();
    if host_lower == "localhost" || host_lower.ends_with(".localhost") {
        if allow_localhost {
            return Ok(());
        }
        return Err(400);
    }

    // Strip IPv6 brackets before parsing
    let host_clean = host
        .strip_prefix('[')
        .unwrap_or(host)
        .strip_suffix(']')
        .unwrap_or(host);

    if let Ok(ip) = host_clean.parse::<IpAddr>() {
        if crate::safe_resolver::is_blocked_with_options(ip, allow_localhost) {
            return Err(400);
        }
    }

    Ok(())
}

fn resolve_api_key_ref(raw: &str) -> String {
    if let Some(var_name) = raw.strip_prefix('$') {
        std::env::var(var_name).unwrap_or_default()
    } else if let Some(var_name) = raw.strip_prefix("env:") {
        std::env::var(var_name).unwrap_or_default()
    } else {
        raw.to_string()
    }
}

/// Header names a provider instance may never set on outbound upstream
/// requests: auth credentials the proxy itself owns, framing headers
/// reqwest manages, and hop-by-hop headers. Compared case-insensitively.
/// `RequestBuilder::header()` appends rather than replaces, so letting an
/// instance carry e.g. `Authorization` would send a duplicate, competing
/// credential alongside the resolved one.
pub(crate) fn is_reserved_header_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "host"
            | "content-length"
            | "content-type"
            | "content-encoding"
            | "transfer-encoding"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "te"
            | "trailer"
            | "upgrade"
            | "cookie"
            | "set-cookie"
    )
}

/// Pre-resolve every candidate deployment's credentials, dropping the ones
/// bound to a missing/inactive provider instance so routing can fail over
/// to the remaining healthy deployments instead of failing the request
/// after the engine already picked the dead one.
pub(crate) async fn filter_unresolvable_deployments<D: Database>(
    db: &D,
    deployments: &[hyperinfer_core::Deployment],
) -> (
    Vec<hyperinfer_core::Deployment>,
    std::collections::HashMap<String, (String, Vec<(String, String)>, Option<String>)>,
) {
    let mut candidates = Vec::with_capacity(deployments.len());
    let mut resolved = std::collections::HashMap::new();
    for deployment in deployments {
        match resolve_deployment_credentials(db, &deployment.api_key_ref).await {
            Ok(credentials) => {
                resolved.insert(deployment.id.clone(), credentials);
                candidates.push(deployment.clone());
            }
            Err(e) => {
                tracing::warn!(
                    deployment_id = %deployment.id,
                    error = %e,
                    "skipping deployment whose provider instance cannot be resolved"
                );
            }
        }
    }
    (candidates, resolved)
}

/// Convert a provider instance's `headers` JSON object into header pairs
/// (string values only; reserved names dropped, anything else dropped).
pub(crate) fn headers_json_to_vec(headers: &Option<serde_json::Value>) -> Vec<(String, String)> {
    match headers {
        Some(serde_json::Value::Object(map)) => map
            .iter()
            .filter_map(|(k, v)| {
                if is_reserved_header_name(k) {
                    None
                } else {
                    v.as_str().map(|s| (k.clone(), s.to_string()))
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Resolve a deployment's stored `api_key_ref` into (key, extra headers,
/// live base_url override).
///
/// The `provider-instance:<id>` form (written when a deployment is created
/// from a saved provider instance) resolves key, headers, AND base_url
/// from the providers row at proxy time — rotating the instance key (or
/// changing its base_url) takes effect without touching deployments, and
/// a missing/inactive instance **fails selection outright** (Err) instead
/// of forwarding with an empty key (which keyless local upstreams would
/// happily serve).
pub(crate) async fn resolve_deployment_credentials<D: Database>(
    db: &D,
    raw: &str,
) -> Result<(String, Vec<(String, String)>, Option<String>), String> {
    if let Some(id) = raw.strip_prefix("provider-instance:") {
        let id = id.trim();
        let instance = db
            .get_provider_instance(id)
            .await
            .map_err(|e| format!("provider instance resolution failed for {id}: {e}"))?
            .ok_or_else(|| format!("provider instance not found: {id}"))?;
        if !instance.is_active {
            return Err(format!("provider instance is inactive: {id}"));
        }
        let key = resolve_api_key_ref(instance.api_key_ref.as_deref().unwrap_or(""));
        let headers = headers_json_to_vec(&instance.headers);
        Ok((key, headers, Some(instance.base_url.clone())))
    } else {
        Ok((resolve_api_key_ref(raw), Vec::new(), None))
    }
}

fn default_base_url_for_provider(provider: &Provider) -> String {
    match provider {
        Provider::Anthropic => "https://api.anthropic.com".to_string(),
        Provider::Gemini => "https://generativelanguage.googleapis.com".to_string(),
        Provider::Antigravity => "https://cloudcode-pa.googleapis.com".to_string(),
        Provider::OpenAI | Provider::Other => "https://api.openai.com".to_string(),
        Provider::Custom(name) => {
            let name = name.to_lowercase();
            if name == "ollama" {
                "http://localhost:11434".to_string()
            } else if name == "llamacpp" || name == "llama.cpp" {
                "http://localhost:8080/v1".to_string()
            } else if name == "vllm" {
                "http://localhost:8000/v1".to_string()
            } else if name == "lmstudio" || name == "lm-studio" {
                "http://localhost:1234/v1".to_string()
            } else {
                "https://api.openai.com".to_string()
            }
        }
    }
}

/// Normalize a deployment's `base_url` for `hyperinfer-providers` (`OpenAiProvider` and
/// `AnthropicProvider` append `/v1/chat/completions` and `/v1/messages` respectively).
fn normalize_provider_base_url(base_url: &str, provider: &Provider) -> String {
    let trimmed = base_url.trim_end_matches('/');
    match provider {
        Provider::OpenAI | Provider::Anthropic | Provider::Other | Provider::Custom(_) => {
            trimmed.trim_end_matches("/v1").to_string()
        }
        Provider::Gemini | Provider::Antigravity => trimmed.to_string(),
    }
}

/// Shared proxy router holding a persistent `RouterEngine`, `RoutingState` (`RedisRoutingState`
/// with graceful `NoopState` fallback), and `ProviderRegistry`.
pub struct ProxyRouter {
    engine: Arc<RouterEngine>,
    state: Arc<dyn RoutingState>,
    providers: Arc<ProviderRegistry>,
    allow_localhost: bool,
}

impl ProxyRouter {
    /// Create an in-memory `ProxyRouter` (for tests or Redis-less environments).
    pub async fn new_in_memory() -> Self {
        let engine = RouterEngine::new(GlobalLimits::default());
        Self::register_all_strategies(&engine).await;
        let providers = Arc::new(ProviderRegistry::new());
        hyperinfer_providers::init_default_registry(&providers);
        Self {
            engine: Arc::new(engine),
            state: Arc::new(NoopState),
            providers,
            allow_localhost: false,
        }
    }

    /// Create a `ProxyRouter` for standalone mode that allows localhost base URLs.
    pub async fn new_standalone() -> Self {
        let engine = RouterEngine::new(GlobalLimits::default());
        Self::register_all_strategies(&engine).await;
        let providers = Arc::new(ProviderRegistry::new());
        hyperinfer_providers::init_default_registry(&providers);
        Self {
            engine: Arc::new(engine),
            state: Arc::new(NoopState),
            providers,
            allow_localhost: true,
        }
    }

    /// Create a `ProxyRouter` backed by `RedisRoutingState`, falling back to `NoopState`
    /// if Redis is unavailable.
    pub async fn with_redis(redis_url: &str) -> Self {
        let engine = RouterEngine::new(GlobalLimits::default());
        Self::register_all_strategies(&engine).await;
        let state: Arc<dyn RoutingState> =
            match RedisRoutingState::new(redis_url, RedisConfig::default()).await {
                Ok(redis_state) => Arc::new(redis_state),
                Err(e) => {
                    warn!(
                        error = %e,
                        "Redis unavailable for server ProxyRouter; falling back to NoopState"
                    );
                    Arc::new(NoopState)
                }
            };
        let providers = Arc::new(ProviderRegistry::new());
        hyperinfer_providers::init_default_registry(&providers);
        let allow_localhost = allow_localhost_upstreams();
        if allow_localhost {
            warn!(
                "ALLOW_LOCALHOST_UPSTREAMS is enabled: loopback upstream URLs (localhost, 127.0.0.1, [::1]) are permitted. \
                 Do not enable in untrusted multi-tenant production deployments."
            );
        }
        Self {
            engine: Arc::new(engine),
            state,
            providers,
            allow_localhost,
        }
    }

    async fn register_all_strategies(engine: &RouterEngine) {
        engine
            .register_strategy(Box::new(WeightedShuffle::new()))
            .await;
        engine
            .register_strategy(Box::new(LatencyBased::new()))
            .await;
        engine.register_strategy(Box::new(LeastBusy::new())).await;
        engine.register_strategy(Box::new(UsageBased::new())).await;
        engine.register_strategy(Box::new(CostBased::new())).await;
    }

    pub fn providers(&self) -> &Arc<ProviderRegistry> {
        &self.providers
    }

    /// Check if localhost URLs are allowed.
    pub fn allows_localhost(&self) -> bool {
        self.allow_localhost
    }

    /// Select a deployment using a per-request `RouterEngine` (to avoid pool races)
    /// while still passing the shared `RoutingState` for metrics/latency/cooldowns.
    pub async fn select_deployment<D: Database>(
        &self,
        db: &D,
        request: &ChatRequest,
        deployments: &[hyperinfer_core::Deployment],
        model_aliases: &HashMap<String, String>,
        auth: Option<&ProxyAuth>,
    ) -> Result<SelectedDeployment, RoutingError> {
        if deployments.is_empty() {
            return Err(RoutingError::NoDeployments(request.model.clone()));
        }

        // Exclude deployments bound to a missing/inactive provider
        // instance up front so the engine fails over to healthy ones;
        // if none remain, selection fails closed.
        let (candidates, resolved_credentials) =
            filter_unresolvable_deployments(db, deployments).await;
        if candidates.is_empty() {
            return Err(RoutingError::AllDeploymentsFailed(request.model.clone()));
        }
        let deployments = &candidates;

        // Build a per-request engine to avoid mutating the shared pool.
        let engine = RouterEngine::new(GlobalLimits::default());
        Self::register_all_strategies(&engine).await;

        for (alias, target) in model_aliases {
            engine.set_alias(alias, target).await;
        }

        if let Ok(Some(config)) = db.get_routing_config().await {
            engine.set_default_strategy(&config.strategy).await;
            if let Ok(groups) =
                serde_json::from_value::<HashMap<String, String>>(config.routing_groups)
            {
                for (model, strategy_name) in groups {
                    engine.set_routing_group(&model, &strategy_name).await;
                }
            }
        }

        let router_deployments: Vec<RouterDeployment> =
            deployments.iter().map(core_to_router_deployment).collect();
        engine.rebuild_pool(router_deployments).await;

        let ctx = RoutingContext {
            team_id: auth.map(|a| a.team_id.clone()),
            ..Default::default()
        };
        // Pass the shared state so metrics/latency/cooldowns are still shared.
        let result = engine
            .select_deployment(&request.model, self.state.as_ref(), &ctx)
            .await?;

        let selected = &result.deployment;
        let base_url = selected
            .base_url
            .clone()
            .unwrap_or_else(|| default_base_url_for_provider(&selected.provider));

        // Look up the original core deployment to extract mutators from metadata.
        let original = deployments.iter().find(|d| d.id == selected.id);
        let mutators = original
            .map(|d| crate::mutators::DeploymentMutators::from_metadata(&d.metadata))
            .unwrap_or_default();

        // Log tokenizer source from deployment metadata
        if let Some(d) = original {
            let tokenizer_config =
                hyperinfer_core::TokenizerConfig::from_metadata(Some(&d.metadata));
            tracing::info!(
                deployment_id = %selected.id,
                model = %selected.model,
                tokenizer_kind = ?tokenizer_config.kind,
                "selecting deployment"
            );
        }

        let (api_key, headers, instance_base_url) = resolved_credentials
            .get(&selected.id)
            .cloned()
            .ok_or_else(|| RoutingError::AllDeploymentsFailed(request.model.clone()))?;
        let base_url = instance_base_url.unwrap_or(base_url);
        Ok(SelectedDeployment {
            deployment: selected.as_ref().clone(),
            base_url,
            api_key,
            headers,
            provider: selected.provider.clone(),
            mutators,
        })
    }

    pub async fn record_success(&self, deployment_id: &str, latency_ms: f64, tokens: u64) {
        self.engine
            .record_success(deployment_id, latency_ms, tokens, self.state.as_ref())
            .await;
    }

    pub async fn record_failure(&self, deployment_id: &str) {
        self.engine
            .record_failure(deployment_id, self.state.as_ref())
            .await;
    }

    pub async fn record_quota_exhausted(&self, deployment_id: &str) {
        self.engine
            .record_quota_exhausted(deployment_id, self.state.as_ref())
            .await;
    }
}

fn core_to_router_deployment(d: &hyperinfer_core::Deployment) -> RouterDeployment {
    let provider = Provider::parse(&d.provider).unwrap_or(Provider::Other);
    let mut router_deployment = RouterDeployment::new(
        d.model.clone(),
        provider,
        d.model.clone(),
        d.api_key_ref.clone(),
    );
    if !d.base_url.is_empty() {
        router_deployment = router_deployment.with_base_url(d.base_url.clone());
    }
    // Preserve the database deployment ID (with_base_url recomputes a hash ID).
    router_deployment.id = d.id.clone();
    router_deployment = router_deployment.with_weight(d.weight);
    if let Some(max_tpm) = d.max_tpm {
        router_deployment = router_deployment.with_tpm_limit(max_tpm as u64);
    }
    if let Some(max_rpm) = d.max_rpm {
        router_deployment = router_deployment.with_rpm_limit(max_rpm as u64);
    }
    if let Some(cost) = d.cost_per_1k_input_tokens {
        router_deployment = router_deployment.with_input_cost(cost);
    }
    if let Some(cost) = d.cost_per_1k_output_tokens {
        router_deployment = router_deployment.with_output_cost(cost);
    }
    router_deployment
}

fn resolve_provider(
    registry: &ProviderRegistry,
    provider: &Provider,
    base_url: &str,
    extra_headers: &[(String, String)],
) -> Result<Arc<dyn LlmProvider>, u16> {
    let default_url = default_base_url_for_provider(provider);
    let normalized = normalize_provider_base_url(base_url, provider);

    if normalized == default_url && extra_headers.is_empty() {
        if let Some(p) = registry.get(&provider.to_string()) {
            return Ok(p);
        }
        tracing::warn!(
            provider = %provider,
            "Provider not found in registry; falling back to default provider construction"
        );
    }

    let normalized_for_logging = normalized.clone();
    match provider {
        Provider::Anthropic => {
            AnthropicProvider::with_base_url_and_headers(normalized, extra_headers.to_vec())
                .map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
                .map_err(|e| {
                    tracing::error!(
                        provider = %provider,
                        base_url = %normalized_for_logging,
                        error = %e,
                        "Failed to construct Anthropic provider"
                    );
                    500u16
                })
        }
        Provider::Gemini => {
            GeminiProvider::with_base_url_and_headers(normalized, extra_headers.to_vec())
                .map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
                .map_err(|e| {
                    tracing::error!(
                        provider = %provider,
                        base_url = %normalized_for_logging,
                        error = %e,
                        "Failed to construct Gemini provider"
                    );
                    500u16
                })
        }
        Provider::Antigravity => GeminiProvider::antigravity_with_base_url(normalized)
            .map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
            .map_err(|e| {
                tracing::error!(
                    provider = %provider,
                    base_url = %normalized_for_logging,
                    error = %e,
                    "Failed to construct Antigravity provider"
                );
                500u16
            }),
        Provider::OpenAI | Provider::Other | Provider::Custom(_) => {
            OpenAiProvider::with_name_base_url_and_headers(
                provider.to_string(),
                normalized,
                extra_headers.to_vec(),
            )
            .map(|p| Arc::new(p) as Arc<dyn LlmProvider>)
            .map_err(|e| {
                tracing::error!(
                    provider = %provider,
                    base_url = %normalized_for_logging,
                    error = %e,
                    "Failed to construct OpenAI-compatible provider"
                );
                500u16
            })
        }
    }
}

fn map_provider_error(err: HyperInferError) -> u16 {
    match err {
        HyperInferError::ApiError { status, .. } => status,
        HyperInferError::RateLimit(_) => 429,
        HyperInferError::UnsupportedStreaming(_) => 400,
        HyperInferError::Unsupported(_) => 400,
        _ => 502,
    }
}

/// Forward a non-streaming `ChatRequest` through `hyperinfer-providers`.
pub async fn forward_chat(
    registry: &ProviderRegistry,
    request: &ChatRequest,
    base_url: &str,
    api_key: &str,
    provider: &Provider,
    allow_localhost: bool,
    extra_headers: &[(String, String)],
) -> Result<ChatResponse, u16> {
    validate_base_url(base_url, allow_localhost)?;
    let llm_provider = resolve_provider(registry, provider, base_url, extra_headers)?;
    llm_provider
        .chat(request, api_key)
        .await
        .map_err(map_provider_error)
}

/// Forward a streaming `ChatRequest` (`stream: true`) through `hyperinfer-providers`.
pub async fn forward_chat_stream(
    registry: &ProviderRegistry,
    request: &ChatRequest,
    base_url: &str,
    api_key: &str,
    provider: &Provider,
    allow_localhost: bool,
    extra_headers: &[(String, String)],
) -> Result<Pin<Box<dyn Stream<Item = Result<ChatChunk, HyperInferError>> + Send>>, u16> {
    validate_base_url(base_url, allow_localhost)?;
    let llm_provider = resolve_provider(registry, provider, base_url, extra_headers)?;
    Ok(llm_provider.stream(request, api_key))
}

/// Forward an embedding request through `hyperinfer-providers`.
pub async fn forward_embed(
    registry: &ProviderRegistry,
    request: &EmbeddingRequest,
    base_url: &str,
    api_key: &str,
    provider: &Provider,
    allow_localhost: bool,
    extra_headers: &[(String, String)],
) -> Result<EmbeddingResponse, u16> {
    validate_base_url(base_url, allow_localhost)?;
    let llm_provider = resolve_provider(registry, provider, base_url, extra_headers)?;
    llm_provider
        .embed(request, api_key)
        .await
        .map_err(map_provider_error)
}

/// Proxy error response type.
#[derive(serde::Serialize)]
pub struct ProxyError {
    pub error: String,
    pub code: u16,
}

impl axum::response::IntoResponse for ProxyError {
    fn into_response(self) -> axum::response::Response {
        let status = axum::http::StatusCode::from_u16(self.code)
            .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        (status, axum::Json(self)).into_response()
    }
}

/// Authenticate an API key from request headers.
pub async fn authenticate_api_key<D: Database>(
    db: &D,
    headers: &axum::http::HeaderMap,
) -> Result<ProxyAuth, ProxyError> {
    let auth_header = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let api_key = auth_header.strip_prefix("Bearer ").unwrap_or("");

    match validate_api_key(db, api_key).await {
        Ok(auth) => Ok(auth),
        Err(status) => Err(ProxyError {
            error: "Invalid or missing API key".to_string(),
            code: status,
        }),
    }
}

/// Check team and per-key rate limits and quotas.
/// Returns the team's TPM limit (if any) for post-response accounting.
pub async fn check_quotas<D: Database + Clone + Send + Sync + 'static, C: ConfigStore>(
    state: &crate::state::AppState<D, C>,
    auth: &ProxyAuth,
    estimated_tokens: u64,
) -> Result<Option<u64>, ProxyError> {
    let mut team_tpm_limit: Option<u64> = None;

    if let Ok(Some(quota)) = state.db.get_quota(&auth.team_id).await {
        if let Some(ref limiter) = state.rate_limiter {
            if quota.rpm_limit > 0 {
                match limiter
                    .check_rpm(&auth.team_id, quota.rpm_limit as u64)
                    .await
                {
                    Ok((false, _)) => {
                        return Err(ProxyError {
                            error: "Team RPM quota exceeded".to_string(),
                            code: 429,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(team_id = %auth.team_id, error = %e, "RPM quota check failed");
                    }
                    Ok((true, _)) => {}
                }
            }
            if quota.tpm_limit > 0 {
                let tpm_limit = quota.tpm_limit as u64;
                team_tpm_limit = Some(tpm_limit);
                match limiter
                    .check_tpm(&auth.team_id, tpm_limit, estimated_tokens)
                    .await
                {
                    Ok(false) => {
                        return Err(ProxyError {
                            error: "Team TPM quota exceeded".to_string(),
                            code: 429,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(team_id = %auth.team_id, error = %e, "TPM quota check failed");
                    }
                    Ok(true) => {}
                }
            }
        }
    }

    // Enforce per-key RPM / TPM limits
    if let Some(ref limiter) = state.rate_limiter {
        if let Some(key_rpm) = auth.rpm_limit {
            if key_rpm > 0 {
                match limiter
                    .check_rpm(&format!("key:{}", auth.api_key_id), key_rpm as u64)
                    .await
                {
                    Ok((false, _)) => {
                        return Err(ProxyError {
                            error: "API key RPM limit exceeded".to_string(),
                            code: 429,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(api_key_id = %auth.api_key_id, error = %e, "Key RPM check failed");
                    }
                    Ok((true, _)) => {}
                }
            }
        }
        if let Some(key_tpm) = auth.tpm_limit {
            if key_tpm > 0 {
                match limiter
                    .check_tpm(
                        &format!("key:{}", auth.api_key_id),
                        key_tpm as u64,
                        estimated_tokens,
                    )
                    .await
                {
                    Ok(false) => {
                        return Err(ProxyError {
                            error: "API key TPM limit exceeded".to_string(),
                            code: 429,
                        });
                    }
                    Err(e) => {
                        tracing::warn!(api_key_id = %auth.api_key_id, error = %e, "Key TPM check failed");
                    }
                    Ok(true) => {}
                }
            }
        }
    }

    Ok(team_tpm_limit)
}

fn set_auth_header(
    headers: &mut reqwest::header::HeaderMap,
    provider: &Provider,
    api_key: &str,
) -> Result<(), u16> {
    if api_key.is_empty() {
        return Ok(());
    }
    match provider {
        Provider::Anthropic => {
            headers.insert("x-api-key", api_key.parse().map_err(|_| 500u16)?);
            headers.insert(
                "anthropic-version",
                "2023-06-01".parse().map_err(|_| 500u16)?,
            );
        }
        _ => {
            headers.insert(
                "authorization",
                format!("Bearer {}", api_key).parse().map_err(|_| 500u16)?,
            );
        }
    }
    Ok(())
}

pub struct SelectedDeployment {
    pub deployment: RouterDeployment,
    pub base_url: String,
    pub api_key: String,
    /// Extra upstream headers resolved from the deployment's provider
    /// instance (empty for plain `api_key_ref` deployments).
    pub headers: Vec<(String, String)>,
    pub provider: Provider,
    pub mutators: crate::mutators::DeploymentMutators,
}

/// Model-only routing probe: select a deployment for a given model name.
/// This is the core routing logic that can be reused by any handler
/// (chat, embeddings, etc.) without requiring a full ChatRequest.
pub async fn select_deployment_for_model<D: Database>(
    db: &D,
    model: &str,
    deployments: &[hyperinfer_core::Deployment],
    model_aliases: &std::collections::HashMap<String, String>,
    _auth: Option<&ProxyAuth>,
) -> Result<SelectedDeployment, RoutingError> {
    if deployments.is_empty() {
        return Err(RoutingError::NoDeployments(model.to_string()));
    }

    // Exclude deployments bound to a missing/inactive provider instance
    // up front so the engine fails over to healthy ones; if none remain,
    // selection fails closed.
    let (candidates, resolved_credentials) = filter_unresolvable_deployments(db, deployments).await;
    if candidates.is_empty() {
        return Err(RoutingError::AllDeploymentsFailed(model.to_string()));
    }
    let deployments = &candidates;

    let engine = RouterEngine::new(GlobalLimits::default());
    engine
        .register_strategy(Box::new(WeightedShuffle::new()))
        .await;
    engine
        .register_strategy(Box::new(LatencyBased::new()))
        .await;
    engine.register_strategy(Box::new(LeastBusy::new())).await;
    engine.register_strategy(Box::new(UsageBased::new())).await;
    engine.register_strategy(Box::new(CostBased::new())).await;

    for (alias, target) in model_aliases {
        engine.set_alias(alias, target).await;
    }

    if let Ok(Some(config)) = db.get_routing_config().await {
        engine.set_default_strategy(&config.strategy).await;

        if let Ok(groups) = serde_json::from_value::<std::collections::HashMap<String, String>>(
            config.routing_groups,
        ) {
            for (model_name, strategy_name) in groups {
                engine.set_routing_group(&model_name, &strategy_name).await;
            }
        }
    }

    for d in deployments {
        let provider = Provider::parse(&d.provider).unwrap_or(Provider::Other);
        let mut router_deployment = RouterDeployment::new(
            d.model.clone(),
            provider,
            d.model.clone(),
            d.api_key_ref.clone(),
        );
        router_deployment.id = d.id.clone();
        if !d.base_url.is_empty() {
            router_deployment = router_deployment.with_base_url(d.base_url.clone());
        }
        router_deployment = router_deployment.with_weight(d.weight);
        if let Some(max_tpm) = d.max_tpm {
            router_deployment = router_deployment.with_tpm_limit(max_tpm as u64);
        }
        if let Some(max_rpm) = d.max_rpm {
            router_deployment = router_deployment.with_rpm_limit(max_rpm as u64);
        }
        if let Some(cost) = d.cost_per_1k_input_tokens {
            router_deployment = router_deployment.with_input_cost(cost);
        }
        if let Some(cost) = d.cost_per_1k_output_tokens {
            router_deployment = router_deployment.with_output_cost(cost);
        }
        engine.add_deployment(router_deployment).await;
    }

    let state_ref = &NoopState;
    let ctx = RoutingContext::default();
    let result = engine.select_deployment(model, state_ref, &ctx).await?;

    let selected = &result.deployment;
    let base_url = selected
        .base_url
        .clone()
        .unwrap_or_else(|| default_base_url_for_provider(&selected.provider));

    // Look up the original core deployment to extract mutators from metadata.
    let mutators = deployments
        .iter()
        .find(|d| d.id == selected.id)
        .map(|d| crate::mutators::DeploymentMutators::from_metadata(&d.metadata))
        .unwrap_or_default();

    let (api_key, headers, instance_base_url) = resolved_credentials
        .get(&selected.id)
        .cloned()
        .ok_or_else(|| RoutingError::AllDeploymentsFailed(model.to_string()))?;
    let base_url = instance_base_url.unwrap_or(base_url);
    Ok(SelectedDeployment {
        deployment: RouterDeployment::new(
            selected.model_name.clone(),
            selected.provider.clone(),
            selected.model.clone(),
            selected.api_key_ref.clone(),
        ),
        base_url,
        api_key,
        headers,
        provider: selected.provider.clone(),
        mutators,
    })
}

/// Thin wrapper around `select_deployment_for_model` for chat requests.
pub async fn select_deployment<D: Database>(
    db: &D,
    request: &ChatRequest,
    deployments: &[hyperinfer_core::Deployment],
    model_aliases: &std::collections::HashMap<String, String>,
    auth: Option<&ProxyAuth>,
) -> Result<SelectedDeployment, RoutingError> {
    select_deployment_for_model(db, &request.model, deployments, model_aliases, auth).await
}

pub async fn forward_request(
    request: &ChatRequest,
    base_url: &str,
    api_key: &str,
    provider: &Provider,
) -> Result<serde_json::Value, u16> {
    let allow_localhost = allow_localhost_upstreams();
    validate_base_url(base_url, allow_localhost)?;

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));

    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "content-type",
        "application/json".parse().map_err(|_| 500u16)?,
    );
    set_auth_header(&mut headers, provider, api_key)?;

    let client = if allow_localhost {
        &*LOCALHOST_HTTP_CLIENT
    } else {
        &*HTTP_CLIENT
    };

    let response = match client
        .post(&url)
        .headers(headers)
        .json(request)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return Err(502),
    };

    let status = response.status();
    let body: serde_json::Value = match response.json().await {
        Ok(b) => b,
        Err(_) => return Err(502),
    };

    if status.is_success() {
        Ok(body)
    } else {
        Err(status.as_u16())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn test_resolve_deployment_credentials_from_provider_instance() {
        use crate::standalone::InMemoryDb;
        use hyperinfer_core::{CreateProviderInstanceRequest, Database as _};

        let db = InMemoryDb::new();
        let instance = db
            .create_provider_instance(CreateProviderInstanceRequest {
                name: "go".to_string(),
                preset_id: Some("opencode-go".to_string()),
                kind: Some("gateway".to_string()),
                base_url: Some("https://opencode.ai/inference/go/openai".to_string()),
                api_key_ref: Some("oc_sk-first".to_string()),
                headers: Some(serde_json::json!({"x-opencode-session": "ses_abc"})),
                is_active: true,
            })
            .await
            .unwrap();

        let (key, headers, base_url) =
            resolve_deployment_credentials(&db, &format!("provider-instance:{}", instance.id))
                .await
                .unwrap();
        assert_eq!(key, "oc_sk-first");
        assert_eq!(
            headers,
            vec![("x-opencode-session".to_string(), "ses_abc".to_string())]
        );
        assert_eq!(
            base_url.as_deref(),
            Some("https://opencode.ai/inference/go/openai")
        );

        // Rotating the instance key is picked up through the same ref form.
        db.update_provider_instance(
            &instance.id,
            hyperinfer_core::UpdateProviderInstanceRequest {
                api_key_ref: Some(Some("oc_sk-rotated".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (key2, _, _) =
            resolve_deployment_credentials(&db, &format!("provider-instance:{}", instance.id))
                .await
                .unwrap();
        assert_eq!(key2, "oc_sk-rotated");

        // Unknown instance fails closed (selection error upstream).
        let missing = resolve_deployment_credentials(&db, "provider-instance:does-not-exist").await;
        assert!(missing.is_err(), "{missing:?}");

        // Inactive instance also fails closed.
        db.update_provider_instance(
            &instance.id,
            hyperinfer_core::UpdateProviderInstanceRequest {
                is_active: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let inactive =
            resolve_deployment_credentials(&db, &format!("provider-instance:{}", instance.id))
                .await;
        assert!(inactive.is_err(), "{inactive:?}");

        // Plain refs keep their existing semantics.
        let (key4, headers4, base4) = resolve_deployment_credentials(&db, "literal-key")
            .await
            .unwrap();
        assert_eq!(key4, "literal-key");
        assert!(headers4.is_empty());
        assert_eq!(base4, None);
    }

    #[test]
    fn test_headers_json_to_vec_filters_reserved_headers() {
        let headers = Some(serde_json::json!({
            "x-opencode-session": "ses_abc",
            "Authorization": "Bearer stolen",
            "host": "evil.example.com",
            "content-type": "text/plain",
            "Content-Length": "5",
            "cookie": "a=b",
        }));
        let vec = headers_json_to_vec(&headers);
        assert_eq!(
            vec,
            vec![("x-opencode-session".to_string(), "ses_abc".to_string())]
        );
    }

    #[tokio::test]
    async fn test_filter_unresolvable_deployments_skips_dead_instances() {
        use crate::standalone::InMemoryDb;

        let db = InMemoryDb::new();
        let dead = hyperinfer_core::Deployment {
            id: "dep-dead".to_string(),
            name: "dead".to_string(),
            provider: "openai".to_string(),
            model: "m".to_string(),
            api_key_ref: "provider-instance:does-not-exist".to_string(),
            base_url: "https://dead.example.com".to_string(),
            is_active: true,
            weight: 1,
            priority: 0,
            max_tpm: None,
            max_rpm: None,
            cost_per_1k_input_tokens: None,
            cost_per_1k_output_tokens: None,
            metadata: serde_json::Value::Null,
            sort_order: 0,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let mut healthy = dead.clone();
        healthy.id = "dep-healthy".to_string();
        healthy.api_key_ref = "literal-key".to_string();

        let (candidates, resolved) = filter_unresolvable_deployments(&db, &[dead, healthy]).await;
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].id, "dep-healthy");
        assert_eq!(
            resolved.get("dep-healthy").map(|(k, _, _)| k.as_str()),
            Some("literal-key")
        );
        assert!(!resolved.contains_key("dep-dead"));
    }

    #[test]
    fn test_normalize_provider_base_url() {
        assert_eq!(
            normalize_provider_base_url("https://api.openai.com/v1/", &Provider::OpenAI),
            "https://api.openai.com"
        );
        assert_eq!(
            normalize_provider_base_url("https://api.anthropic.com/v1", &Provider::Anthropic),
            "https://api.anthropic.com"
        );
        assert_eq!(
            normalize_provider_base_url(
                "https://generativelanguage.googleapis.com/",
                &Provider::Gemini
            ),
            "https://generativelanguage.googleapis.com"
        );
    }

    #[test]
    fn test_validate_base_url_blocks_ssrf_targets() {
        assert!(validate_base_url("https://api.openai.com/v1", false).is_ok());
        assert!(validate_base_url("http://localhost:8080", false).is_err());
        assert!(validate_base_url("http://sub.localhost:8080", false).is_err());
        assert!(validate_base_url("http://[::1]:8080", false).is_err());
        assert!(validate_base_url("http://127.0.0.1:8080", false).is_err());
        assert!(validate_base_url("ftp://example.com", false).is_err());
    }

    #[test]
    fn test_validate_base_url_allows_localhost_when_enabled() {
        assert!(validate_base_url("http://localhost:8080", true).is_ok());
        assert!(validate_base_url("http://sub.localhost:8080", true).is_ok());
        assert!(validate_base_url("http://[::1]:8080", true).is_ok());
        assert!(validate_base_url("http://127.0.0.1:8080", true).is_ok());
        assert!(validate_base_url("ftp://example.com", true).is_err());
    }

    #[test]
    fn test_resolve_provider_uses_registry_and_custom_urls() {
        let registry = ProviderRegistry::new();
        hyperinfer_providers::init_default_registry(&registry);

        let openai = resolve_provider(
            &registry,
            &Provider::OpenAI,
            "https://api.openai.com/v1",
            &[],
        )
        .expect("openai");
        assert_eq!(openai.name(), "openai");

        let anthropic = resolve_provider(
            &registry,
            &Provider::Anthropic,
            "https://api.anthropic.com/v1",
            &[],
        )
        .expect("anthropic");
        assert_eq!(anthropic.name(), "anthropic");

        let custom = resolve_provider(
            &registry,
            &Provider::Anthropic,
            "https://proxy.example.com/v1",
            &[],
        )
        .expect("custom anthropic");
        assert_eq!(custom.name(), "anthropic");

        // Extra headers should be passed through to Anthropic and Gemini providers.
        let headers = vec![("x-gateway-session".to_string(), "ses_test".to_string())];
        let anthropic_with_headers = resolve_provider(
            &registry,
            &Provider::Anthropic,
            "https://api.anthropic.com/v1",
            &headers,
        )
        .expect("anthropic with headers");
        assert_eq!(anthropic_with_headers.name(), "anthropic");
        // Headers bypass the cached registry entry (new instance created)
        assert!(
            !Arc::ptr_eq(&anthropic_with_headers, &registry.get("anthropic").unwrap()),
            "anthropic with headers should not be the cached registry instance"
        );

        let gemini_with_headers = resolve_provider(
            &registry,
            &Provider::Gemini,
            "https://generativelanguage.googleapis.com",
            &headers,
        )
        .expect("gemini with headers");
        assert_eq!(gemini_with_headers.name(), "gemini");
        assert!(
            !Arc::ptr_eq(&gemini_with_headers, &registry.get("gemini").unwrap()),
            "gemini with headers should not be the cached registry instance"
        );

        // Verify that a missing provider in the registry falls back to default construction
        let empty_registry = ProviderRegistry::new();
        let fallback = resolve_provider(
            &empty_registry,
            &Provider::OpenAI,
            "https://api.openai.com/v1",
            &[],
        )
        .expect("fallback openai");
        assert_eq!(fallback.name(), "openai");
    }

    #[test]
    fn test_parse_allow_localhost_env() {
        // False cases
        assert!(!parse_allow_localhost_env(None));
        assert!(!parse_allow_localhost_env(Some("")));
        assert!(!parse_allow_localhost_env(Some("false")));
        assert!(!parse_allow_localhost_env(Some("0")));
        assert!(!parse_allow_localhost_env(Some("no")));
        assert!(!parse_allow_localhost_env(Some("yes")));

        // True cases
        assert!(parse_allow_localhost_env(Some("true")));
        assert!(parse_allow_localhost_env(Some("TRUE")));
        assert!(parse_allow_localhost_env(Some(" True ")));
        assert!(parse_allow_localhost_env(Some("1")));
        assert!(parse_allow_localhost_env(Some(" 1 ")));
    }

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// RAII guard that restores or removes an environment variable on drop.
    struct EnvVarGuard {
        name: String,
        restore: Option<String>,
    }

    impl EnvVarGuard {
        fn set(name: &str, value: &str) -> Self {
            let restore = std::env::var(name).ok();
            std::env::set_var(name, value);
            Self {
                name: name.to_string(),
                restore,
            }
        }

        fn remove(name: &str) -> Self {
            let restore = std::env::var(name).ok();
            std::env::remove_var(name);
            Self {
                name: name.to_string(),
                restore,
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.restore.take() {
                Some(value) => std::env::set_var(&self.name, value),
                None => std::env::remove_var(&self.name),
            }
        }
    }

    #[tokio::test]
    async fn test_proxy_router_with_redis_allow_localhost_default_and_opt_in() {
        let _env_lock = ENV_LOCK.lock().await;

        // Default: ALLOW_LOCALHOST_UPSTREAMS unset -> false
        let _guard = EnvVarGuard::remove("ALLOW_LOCALHOST_UPSTREAMS");
        let router = ProxyRouter::with_redis("redis://127.0.0.1:1").await;
        assert!(!router.allows_localhost());
        assert!(validate_base_url("http://127.0.0.1:9931", router.allows_localhost()).is_err());

        // Opt-in: ALLOW_LOCALHOST_UPSTREAMS=true -> true
        let _guard = EnvVarGuard::set("ALLOW_LOCALHOST_UPSTREAMS", "true");
        let router = ProxyRouter::with_redis("redis://127.0.0.1:1").await;
        assert!(router.allows_localhost());
        assert!(validate_base_url("http://127.0.0.1:9931", router.allows_localhost()).is_ok());
        assert!(validate_base_url("http://localhost:11434", router.allows_localhost()).is_ok());
        assert!(validate_base_url("http://[::1]:8080", router.allows_localhost()).is_ok());
        // Private and metadata ranges should still be blocked
        assert!(validate_base_url(
            "http://169.254.169.254/latest/meta-data",
            router.allows_localhost()
        )
        .is_err());
        assert!(validate_base_url("http://10.0.0.1:8080", router.allows_localhost()).is_err());
    }

    #[tokio::test]
    async fn test_forward_request_respects_allow_localhost_upstreams() {
        let _env_lock = ENV_LOCK.lock().await;

        let request = ChatRequest {
            model: "test".to_string(),
            messages: vec![],
            ..Default::default()
        };

        // With ALLOW_LOCALHOST_UPSTREAMS unset, forward_request should fail with 400
        // before any HTTP request is made.
        let _guard = EnvVarGuard::remove("ALLOW_LOCALHOST_UPSTREAMS");
        let result = forward_request(
            &request,
            "http://127.0.0.1:9931",
            "test-key",
            &Provider::OpenAI,
        )
        .await;
        assert_eq!(result, Err(400));

        // Start a minimal HTTP server on an ephemeral port for the success case
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let port = addr.port();

        let server_handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let mut reader = tokio::io::BufReader::new(stream);
            let _ = reader.read(&mut buf).await.unwrap();
            let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"id\":\"ok\"}";
            let mut stream = reader.into_inner();
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
        });

        // With ALLOW_LOCALHOST_UPSTREAMS=true, forward_request should succeed
        let _guard = EnvVarGuard::set("ALLOW_LOCALHOST_UPSTREAMS", "true");
        let result = forward_request(
            &request,
            &format!("http://127.0.0.1:{}", port),
            "test-key",
            &Provider::OpenAI,
        )
        .await;
        assert!(result.is_ok());
        let body = result.unwrap();
        assert_eq!(body["id"], "ok");

        let _ = tokio::join!(server_handle);
    }

    #[tokio::test]
    async fn test_proxy_error_into_response_preserves_status_and_code() {
        use axum::response::IntoResponse;

        let response = ProxyError {
            error: "Access denied to model".to_string(),
            code: 403,
        }
        .into_response();
        assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);

        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["error"], "Access denied to model");
        assert_eq!(json["code"], 403);
    }
}
