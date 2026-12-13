//! Admin CRUD for persisted provider instances (`/v1/admin/provider-instances`).
//!
//! Secrets are write-only: `api_key_ref` follows deployments semantics
//! (`$VAR`/`env:VAR`/literal) and is never serialized back; views expose
//! only `api_key_configured` + a masked hint. Creation may reference a
//! shared-catalog preset (`preset_id`) to prefill kind/base_url/headers.

use axum::{
    extract::{Json, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use hyperinfer_core::{
    find_provider_preset, ConfigStore, CreateProviderInstanceRequest, Database, DbError,
    PresetKind, ProviderInstance, UpdateProviderInstanceRequest,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::auth::RequireAdmin;
use crate::routes::catalog::{resolve_caller, CallerIdentity, ModelsRouteState};

/// REST DTOs mirror the core request types (core stays utoipa-free).
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateProviderInstanceRequestBody {
    pub name: String,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key_ref: Option<String>,
    #[serde(default)]
    pub headers: Option<serde_json::Value>,
    #[serde(default = "default_true")]
    pub is_active: bool,
}

fn default_true() -> bool {
    true
}

impl From<CreateProviderInstanceRequestBody> for CreateProviderInstanceRequest {
    fn from(body: CreateProviderInstanceRequestBody) -> Self {
        Self {
            name: body.name,
            preset_id: body.preset_id,
            kind: body.kind,
            base_url: body.base_url,
            api_key_ref: body.api_key_ref,
            headers: body.headers,
            is_active: body.is_active,
        }
    }
}

fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
pub struct UpdateProviderInstanceRequestBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub preset_id: Option<Option<String>>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub api_key_ref: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub headers: Option<Option<serde_json::Value>>,
    #[serde(default)]
    pub is_active: Option<bool>,
}

impl From<UpdateProviderInstanceRequestBody> for UpdateProviderInstanceRequest {
    fn from(body: UpdateProviderInstanceRequestBody) -> Self {
        Self {
            name: body.name,
            preset_id: body.preset_id,
            kind: body.kind,
            base_url: body.base_url,
            api_key_ref: body.api_key_ref,
            headers: body.headers,
            is_active: body.is_active,
        }
    }
}
use crate::state::AppState;

const RESERVED_INSTANCE_NAMES: &[&str] = &["openai", "anthropic", "gemini", "antigravity", "other"];

/// Admin view of a provider instance: everything except the secret itself.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProviderInstanceView {
    pub id: String,
    pub name: String,
    pub preset_id: Option<String>,
    pub kind: String,
    pub base_url: String,
    pub api_key_configured: bool,
    pub masked_hint: Option<String>,
    pub headers: Option<serde_json::Value>,
    pub is_active: bool,
    #[schema(value_type = String)]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String)]
    pub updated_at: DateTime<Utc>,
}

impl From<&ProviderInstance> for ProviderInstanceView {
    fn from(instance: &ProviderInstance) -> Self {
        let key = instance
            .api_key_ref
            .as_deref()
            .filter(|k| !k.trim().is_empty());
        Self {
            id: instance.id.clone(),
            name: instance.name.clone(),
            preset_id: instance.preset_id.clone(),
            kind: instance.kind.clone(),
            base_url: instance.base_url.clone(),
            api_key_configured: key.is_some(),
            masked_hint: key.map(mask_provider_key),
            headers: instance.headers.clone(),
            is_active: instance.is_active,
            created_at: instance.created_at,
            updated_at: instance.updated_at,
        }
    }
}

fn mask_provider_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() < 12 {
        return "****".to_string();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{}...{}", prefix, suffix)
}

pub fn validate_instance_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("name must not be empty".to_string());
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(format!("name must not contain '/' or '\\': {name:?}"));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(format!("name must not contain whitespace: {name:?}"));
    }
    if RESERVED_INSTANCE_NAMES.contains(&trimmed.to_lowercase().as_str()) {
        return Err(format!(
            "'{trimmed}' is reserved for a built-in provider; pick another name"
        ));
    }
    Ok(())
}

fn kind_str(kind: PresetKind) -> &'static str {
    match kind {
        PresetKind::Local => "local",
        PresetKind::Gateway => "gateway",
        PresetKind::Custom => "custom",
    }
}

fn validate_kind_value(kind: &str) -> Result<(), String> {
    match kind {
        "local" | "gateway" | "custom" => Ok(()),
        other => Err(format!(
            "kind must be 'local', 'gateway', or 'custom', got '{other}'"
        )),
    }
}

fn validate_url(base_url: &str) -> Result<String, String> {
    crate::proxy::validate_base_url(base_url, crate::proxy::allow_localhost_upstreams()).map_err(
        |code| {
            if crate::proxy::is_localhost_url(base_url) {
                format!(
                    "Invalid or blocked base_url (HTTP {code}): localhost upstreams are \
                     blocked by default — set ALLOW_LOCALHOST_UPSTREAMS=true on the \
                     server to allow them"
                )
            } else {
                format!("Invalid or blocked base_url (HTTP {code})")
            }
        },
    )?;
    Ok(base_url.trim().trim_end_matches('/').to_string())
}

/// Fields resolved for creation after preset prefill + validation.
pub struct ResolvedProviderFields {
    pub preset_id: Option<String>,
    pub kind: String,
    pub base_url: String,
    pub headers: Option<serde_json::Value>,
}

pub fn resolve_create_fields(
    req: &CreateProviderInstanceRequest,
) -> Result<ResolvedProviderFields, String> {
    validate_instance_name(&req.name)?;
    validate_headers(&req.headers)?;

    let preset = match &req.preset_id {
        Some(id) => {
            Some(find_provider_preset(id).ok_or_else(|| format!("unknown preset_id '{id}'"))?)
        }
        None => None,
    };

    let kind = match &req.kind {
        Some(k) => {
            validate_kind_value(k)?;
            k.clone()
        }
        None => match &preset {
            Some(p) => kind_str(p.kind).to_string(),
            None => "custom".to_string(),
        },
    };

    let base_url = match &req.base_url {
        Some(url) if !url.trim().is_empty() => validate_url(url)?,
        _ => match &preset {
            Some(p) if !p.default_base_url.is_empty() => validate_url(&p.default_base_url)?,
            _ => return Err("base_url is required when the preset has no default".to_string()),
        },
    };

    let headers = match &req.headers {
        Some(h) => Some(h.clone()),
        None => match &preset {
            Some(p) if p.requires_session_header => Some(serde_json::json!({
                "x-opencode-session": format!("ses_{}", uuid::Uuid::new_v4().simple())
            })),
            _ => None,
        },
    };

    Ok(ResolvedProviderFields {
        preset_id: preset
            .as_ref()
            .map(|p| p.id.clone())
            .or_else(|| req.preset_id.clone()),
        kind,
        base_url,
        headers,
    })
}

/// Headers must be a string→string JSON object with parseable header
/// names/values, or they would be silently dropped at request time.
fn validate_headers(headers: &Option<serde_json::Value>) -> Result<(), String> {
    use std::str::FromStr;
    let Some(value) = headers else {
        return Ok(());
    };
    let Some(obj) = value.as_object() else {
        return Err("headers must be a JSON object".to_string());
    };
    for (name, val) in obj {
        reqwest::header::HeaderName::from_str(name)
            .map_err(|_| format!("invalid header name '{name}'"))?;
        if crate::proxy::is_reserved_header_name(name) {
            return Err(format!(
                "header '{name}' is reserved (auth/framing/hop-by-hop) and cannot be set"
            ));
        }
        let s = val
            .as_str()
            .ok_or_else(|| format!("header '{name}' value must be a string"))?;
        reqwest::header::HeaderValue::from_str(s)
            .map_err(|_| format!("invalid value for header '{name}'"))?;
    }
    Ok(())
}

fn validate_update_fields(
    req: &mut UpdateProviderInstanceRequest,
) -> Result<Option<String>, String> {
    if let Some(name) = req.name.clone() {
        validate_instance_name(&name)?;
        req.name = Some(name.trim().to_string());
    }
    if let Some(kind) = &req.kind {
        validate_kind_value(kind)?;
    }
    if let Some(url) = req.base_url.clone() {
        req.base_url = Some(validate_url(&url)?);
    }
    if let Some(Some(headers)) = &req.headers {
        validate_headers(&Some(headers.clone()))?;
    }
    // Returns the preset kind when a preset is being set (for kind prefill).
    // Explicit null (Some(None)) clears the preset and prefills nothing.
    match &req.preset_id.clone() {
        Some(Some(id)) => {
            let preset =
                find_provider_preset(id).ok_or_else(|| format!("unknown preset_id '{id}'"))?;
            // Write the canonical preset id back (aliases like "nvidia" or
            // "Go" must not persist — POST does the same via resolve).
            req.preset_id = Some(Some(preset.id.clone()));
            Ok(Some(kind_str(preset.kind).to_string()))
        }
        _ => Ok(None),
    }
}

fn map_db_error(e: DbError, not_found: &'static str) -> axum::response::Response {
    match e {
        DbError::InvalidUuid => (StatusCode::BAD_REQUEST, "Invalid UUID").into_response(),
        DbError::NotFound => (StatusCode::NOT_FOUND, not_found).into_response(),
        DbError::UniqueViolation(msg) => (StatusCode::CONFLICT, msg).into_response(),
        DbError::ValidationError(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to process provider instance",
        )
            .into_response(),
    }
}

/// `GET /v1/admin/provider-instances` — list configured provider instances.
/// `GET /v1/admin/provider-instances` — list all instances (masked).
#[utoipa::path(
    get,
    path = "/v1/admin/provider-instances",
    responses(
        (status = 200, description = "List of provider instances", body = Vec<ProviderInstanceView>),
        (status = 403, description = "Admin access required")
    ),
    tag = "providers"
)]
pub async fn list_provider_instances<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
) -> impl IntoResponse {
    match state.db.list_provider_instances().await {
        Ok(instances) => {
            let views: Vec<ProviderInstanceView> =
                instances.iter().map(ProviderInstanceView::from).collect();
            Json(views).into_response()
        }
        Err(e) => map_db_error(e, "Provider instance not found"),
    }
}

/// `GET /v1/admin/provider-instances/{id}` — fetch one instance (masked).
#[utoipa::path(
    get,
    path = "/v1/admin/provider-instances/{id}",
    params(("id" = String, Path, description = "Provider instance ID")),
    responses(
        (status = 200, description = "Provider instance found", body = ProviderInstanceView),
        (status = 403, description = "Admin access required"),
        (status = 404, description = "Provider instance not found")
    ),
    tag = "providers"
)]
pub async fn get_provider_instance<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.get_provider_instance(&id).await {
        Ok(Some(instance)) => Json(ProviderInstanceView::from(&instance)).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "Provider instance not found").into_response(),
        Err(e) => map_db_error(e, "Provider instance not found"),
    }
}

/// `POST /v1/admin/provider-instances` — create an instance (preset-prefilled).
#[utoipa::path(
    post,
    path = "/v1/admin/provider-instances",
    responses(
        (status = 201, description = "Provider instance created", body = ProviderInstanceView),
        (status = 400, description = "Invalid request"),
        (status = 403, description = "Admin access required"),
        (status = 409, description = "Name already exists")
    ),
    tag = "providers"
)]
pub async fn create_provider_instance<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
    Json(body): Json<CreateProviderInstanceRequestBody>,
) -> impl IntoResponse {
    let req: CreateProviderInstanceRequest = body.into();
    let fields = match resolve_create_fields(&req) {
        Ok(f) => f,
        Err(msg) => return (StatusCode::BAD_REQUEST, msg).into_response(),
    };
    let create_req = CreateProviderInstanceRequest {
        name: req.name.trim().to_string(),
        preset_id: fields.preset_id,
        kind: Some(fields.kind),
        base_url: Some(fields.base_url),
        api_key_ref: req.api_key_ref.filter(|k| !k.trim().is_empty()),
        headers: fields.headers,
        is_active: req.is_active,
    };
    match state.db.create_provider_instance(create_req).await {
        Ok(instance) => (
            StatusCode::CREATED,
            Json(ProviderInstanceView::from(&instance)),
        )
            .into_response(),
        Err(e) => map_db_error(e, "Provider instance not found"),
    }
}

/// `PUT /v1/admin/provider-instances/{id}` — partial update; blank
/// `api_key_ref` keeps the stored secret, explicit `null` clears it.
#[utoipa::path(
    put,
    path = "/v1/admin/provider-instances/{id}",
    params(("id" = String, Path, description = "Provider instance ID")),
    responses(
        (status = 200, description = "Provider instance updated", body = ProviderInstanceView),
        (status = 400, description = "Invalid request"),
        (status = 403, description = "Admin access required"),
        (status = 404, description = "Provider instance not found"),
        (status = 409, description = "Name already exists")
    ),
    tag = "providers"
)]
pub async fn update_provider_instance<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
    Json(body): Json<UpdateProviderInstanceRequestBody>,
) -> impl IntoResponse {
    let mut req: UpdateProviderInstanceRequest = body.into();
    let preset_kind = match validate_update_fields(&mut req) {
        Ok(k) => k,
        Err(msg) => return (StatusCode::BAD_REQUEST, msg).into_response(),
    };
    if req.kind.is_none() {
        req.kind = preset_kind;
    }
    // Blank string = keep existing secret (gateway-settings pattern);
    // explicit null (Some(None)) clears it at the DB layer.
    if let Some(Some(k)) = &req.api_key_ref {
        if k.trim().is_empty() {
            req.api_key_ref = None;
        }
    }
    match state.db.update_provider_instance(&id, req).await {
        Ok(instance) => Json(ProviderInstanceView::from(&instance)).into_response(),
        Err(e) => map_db_error(e, "Provider instance not found"),
    }
}

/// `DELETE /v1/admin/provider-instances/{id}` — remove an instance.
#[utoipa::path(
    delete,
    path = "/v1/admin/provider-instances/{id}",
    params(("id" = String, Path, description = "Provider instance ID")),
    responses(
        (status = 204, description = "Provider instance deleted"),
        (status = 403, description = "Admin access required"),
        (status = 404, description = "Provider instance not found")
    ),
    tag = "providers"
)]
pub async fn delete_provider_instance<D: Database, C: ConfigStore>(
    State(state): State<AppState<D, C>>,
    _admin: RequireAdmin,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.delete_provider_instance(&id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => map_db_error(e, "Provider instance not found"),
    }
}

/// Client-visible summary of a configured instance: visibility only —
/// deliberately carries NO `base_url`, `masked_hint`, `api_key_ref`, or
/// `headers` (internal topology stays admin-only).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PublicProviderInstanceView {
    pub name: String,
    pub preset_id: Option<String>,
    pub kind: String,
    pub is_active: bool,
    pub api_key_configured: bool,
}

impl From<&ProviderInstance> for PublicProviderInstanceView {
    fn from(instance: &ProviderInstance) -> Self {
        Self {
            name: instance.name.clone(),
            preset_id: instance.preset_id.clone(),
            kind: instance.kind.clone(),
            is_active: instance.is_active,
            api_key_configured: instance
                .api_key_ref
                .as_deref()
                .map(|k| !k.trim().is_empty())
                .unwrap_or(false),
        }
    }
}

/// `GET /v1/providers` — secret-free visibility for connected clients
/// (virtual API key or JWT required; anonymous callers are rejected).
pub async fn list_public_providers<D: Database>(
    State(state): State<ModelsRouteState<D>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    match resolve_caller(&state, &headers).await {
        CallerIdentity::Anonymous => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "authentication required"})),
        )
            .into_response(),
        _ => match state.db.list_provider_instances().await {
            Ok(instances) => {
                let mut views: Vec<PublicProviderInstanceView> = instances
                    .iter()
                    .filter(|i| i.is_active)
                    .map(PublicProviderInstanceView::from)
                    .collect();
                views.sort_by_key(|v| v.name.to_lowercase());
                Json(views).into_response()
            }
            Err(e) => map_db_error(e, "Provider instance not found"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use hyperinfer_core::{CreateProviderInstanceRequest, ProviderInstance};

    fn sample_instance() -> ProviderInstance {
        ProviderInstance {
            id: "00000000-0000-0000-0000-0000000000aa".to_string(),
            name: "nim".to_string(),
            preset_id: Some("nim".to_string()),
            kind: "custom".to_string(),
            api_key_ref: Some("nvapi-super-secret".to_string()),
            base_url: "https://integrate.api.nvidia.com/v1".to_string(),
            headers: None,
            is_active: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn test_resolve_create_fields_from_preset() {
        let req = CreateProviderInstanceRequest {
            name: "go".to_string(),
            preset_id: Some("opencode-go".to_string()),
            kind: None,
            base_url: None,
            api_key_ref: Some("oc_sk-x".to_string()),
            headers: None,
            is_active: true,
        };
        let fields = resolve_create_fields(&req).expect("preset resolves");
        assert_eq!(fields.kind, "gateway");
        assert_eq!(fields.base_url, "https://opencode.ai/inference/go/openai");
        let headers = fields.headers.expect("session header prefilled");
        let session = headers
            .get("x-opencode-session")
            .and_then(|v| v.as_str())
            .unwrap();
        assert!(session.starts_with("ses_"), "{session}");
    }

    #[test]
    fn test_resolve_create_fields_explicit_wins() {
        let req = CreateProviderInstanceRequest {
            name: "my-nim".to_string(),
            preset_id: Some("nim".to_string()),
            kind: Some("custom".to_string()),
            base_url: Some("https://proxy.example.com/v1".to_string()),
            api_key_ref: None,
            headers: Some(serde_json::json!({"x-extra": "1"})),
            is_active: true,
        };
        let fields = resolve_create_fields(&req).unwrap();
        assert_eq!(fields.base_url, "https://proxy.example.com/v1");
        assert_eq!(fields.headers.unwrap().get("x-extra").unwrap(), "1");
    }

    #[test]
    fn test_resolve_create_fields_rejects_bad_inputs() {
        let base = CreateProviderInstanceRequest {
            name: "x".to_string(),
            preset_id: None,
            kind: Some("custom".to_string()),
            base_url: Some("https://example.com".to_string()),
            api_key_ref: None,
            headers: None,
            is_active: true,
        };
        // Unknown preset.
        let mut req = base.clone();
        req.preset_id = Some("nope".to_string());
        assert!(resolve_create_fields(&req).is_err());
        // Reserved + case-variant names.
        for reserved in ["OpenAI", "ANTHROPIC", "other"] {
            let mut req = base.clone();
            req.name = reserved.to_string();
            assert!(resolve_create_fields(&req).is_err(), "{reserved}");
        }
        // Slash names.
        let mut req = base.clone();
        req.name = "a/b".to_string();
        assert!(resolve_create_fields(&req).is_err());
        // Bad kind.
        let mut req = base.clone();
        req.kind = Some("weird".to_string());
        assert!(resolve_create_fields(&req).is_err());
        // SSRF-invalid URL (ftp scheme).
        let mut req = base.clone();
        req.base_url = Some("ftp://example.com".to_string());
        assert!(resolve_create_fields(&req).is_err());
        // Missing base_url without a preset default.
        let mut req = base.clone();
        req.base_url = None;
        assert!(resolve_create_fields(&req).is_err());
        // Malformed headers (non-string value / invalid name) fail at save.
        let mut req = base.clone();
        req.headers = Some(serde_json::json!({"x-num": 3}));
        assert!(resolve_create_fields(&req).is_err());
        let mut req = base.clone();
        req.headers = Some(serde_json::json!({"bad name": "v"}));
        assert!(resolve_create_fields(&req).is_err());
        // Reserved / hop-by-hop headers are rejected at save (case-insensitive):
        // reqwest's RequestBuilder::header() appends, so an `Authorization`
        // extra would ride alongside the real credential.
        for reserved in [
            "authorization",
            "Authorization",
            "host",
            "content-length",
            "Content-Length",
            "content-type",
            "transfer-encoding",
            "connection",
            "proxy-authorization",
            "cookie",
        ] {
            let mut req = base.clone();
            req.headers = Some(serde_json::json!({reserved: "x"}));
            assert!(
                resolve_create_fields(&req).is_err(),
                "reserved header {reserved} must be rejected"
            );
        }
    }

    #[test]
    fn test_validate_update_fields_canonicalizes_preset_alias() {
        let mut req = hyperinfer_core::UpdateProviderInstanceRequest {
            preset_id: Some(Some("nvidia".to_string())),
            ..Default::default()
        };
        let kind = validate_update_fields(&mut req).unwrap();
        assert_eq!(req.preset_id, Some(Some("nim".to_string())));
        assert_eq!(kind.as_deref(), Some("custom"));
    }

    #[tokio::test]
    async fn test_list_public_providers_requires_auth_and_hides_topology() {
        use crate::auth::create_auth_token;
        use crate::routes::catalog::{CatalogState, ModelsRouteState};
        use crate::standalone::InMemoryDb;
        use axum::{routing::get, Router};
        use axum_test::TestServer;
        use hyperinfer_core::{Database as _, User};
        use std::sync::Arc;

        let db = InMemoryDb::new();
        db.create_provider_instance(CreateProviderInstanceRequest {
            name: "nim".to_string(),
            preset_id: Some("nim".to_string()),
            kind: Some("custom".to_string()),
            base_url: Some("https://integrate.api.nvidia.com/v1".to_string()),
            api_key_ref: Some("nvapi-secret".to_string()),
            headers: None,
            is_active: true,
        })
        .await
        .unwrap();
        db.create_provider_instance(CreateProviderInstanceRequest {
            name: "retired".to_string(),
            preset_id: None,
            kind: Some("custom".to_string()),
            base_url: Some("https://retired.example.com".to_string()),
            api_key_ref: None,
            headers: None,
            is_active: false,
        })
        .await
        .unwrap();

        let secret = "test-secret-12345678901234567890";
        let app = Router::new()
            .route("/v1/providers", get(list_public_providers::<InMemoryDb>))
            .with_state(ModelsRouteState {
                db: db.clone(),
                catalog: CatalogState::new(),
                jwt_secret: Arc::new(secret.to_string()),
            });
        let server = TestServer::new(app);

        // Anonymous -> 401, no topology leaked.
        let unauth = server.get("/v1/providers").await;
        assert_eq!(unauth.status_code(), 401);
        assert!(!unauth.text().contains("integrate.api.nvidia.com"));

        // JWT caller -> 200, active only, secret-free fields only.
        let user = User {
            id: "user-1".to_string(),
            team_id: "team-1".to_string(),
            email: "u@example.com".to_string(),
            role: "user".to_string(),
            password_hash: None,
            created_at: Utc::now(),
        };
        let token = create_auth_token(&user, secret, 3600).unwrap();
        let resp = server
            .get("/v1/providers")
            .add_header("Authorization", format!("Bearer {token}"))
            .await;
        assert_eq!(resp.status_code(), 200, "body: {}", resp.text());
        let body: serde_json::Value = resp.json();
        let arr = body.as_array().expect("providers array");
        assert_eq!(arr.len(), 1, "inactive instance must be excluded: {body}");
        assert_eq!(arr[0]["name"].as_str().unwrap(), "nim");
        assert!(arr[0]["api_key_configured"].as_bool().unwrap());
        for forbidden in ["base_url", "masked_hint", "api_key_ref", "headers"] {
            assert!(
                arr[0].get(forbidden).is_none(),
                "public view must not contain {forbidden}: {body}"
            );
        }

        // A virtual API key caller is authenticated too (HyperCode's
        // gateway mode presents exactly this credential class).
        db.create_api_key(
            &hyperinfer_core::hash_key("vk-provider-test"),
            "user-1",
            "team-1",
            Some("test".to_string()),
        )
        .await
        .unwrap();
        let vk_resp = server
            .get("/v1/providers")
            .add_header("Authorization", "Bearer vk-provider-test")
            .await;
        assert_eq!(vk_resp.status_code(), 200, "body: {}", vk_resp.text());
    }

    #[test]
    fn test_provider_instance_view_masks_and_never_leaks_key() {
        let view = ProviderInstanceView::from(&sample_instance());
        assert!(view.api_key_configured);
        let hint = view.masked_hint.as_deref().expect("hint");
        assert!(hint.contains("nvap"), "{hint}");
        assert!(!hint.contains("super-secret"), "{hint}");
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("nvapi-super-secret"), "{json}");
        assert!(!json.contains("api_key_ref"), "{json}");
    }

    #[tokio::test]
    async fn test_provider_instances_http_crud_write_only_semantics() {
        use crate::auth::{auth_middleware, create_auth_token};
        use crate::standalone::{InMemoryConfigStore, InMemoryDb};
        use axum::{middleware, routing::get, Router};
        use axum_test::TestServer;
        use hyperinfer_core::{Config, PluginPipeline, User};
        use std::collections::HashMap;
        use std::sync::Arc;
        use tokio::sync::RwLock;

        let secret = "provider-crud-secret-1234567890";
        let runtime_config = Arc::new(RwLock::new(Config {
            api_keys: HashMap::new(),
            routing_rules: Vec::new(),
            quotas: HashMap::new(),
            model_aliases: HashMap::new(),
            default_provider: None,
        }));
        let state = AppState {
            config: runtime_config.clone(),
            db: InMemoryDb::new(),
            config_manager: InMemoryConfigStore::new(runtime_config),
            admin_token: Arc::new("admin-tok".to_string()),
            jwt_secret: Arc::new(secret.to_string()),
            proxy_router: None,
            rate_limiter: None,
            plugins: PluginPipeline::new(),
        };
        let app = Router::new()
            .route(
                "/v1/admin/provider-instances",
                get(list_provider_instances).post(create_provider_instance),
            )
            .route(
                "/v1/admin/provider-instances/{id}",
                get(get_provider_instance)
                    .put(update_provider_instance)
                    .delete(delete_provider_instance),
            )
            .layer(middleware::from_fn_with_state(
                state.jwt_secret.clone(),
                auth_middleware,
            ))
            .with_state(state);
        let server = TestServer::new(app);

        let mk_user = |role: &str| User {
            id: format!("u-{role}"),
            team_id: "t-1".to_string(),
            email: format!("{role}@example.com"),
            role: role.to_string(),
            password_hash: None,
            created_at: Utc::now(),
        };
        let admin_token = create_auth_token(&mk_user("admin"), secret, 3600).unwrap();
        let member_token = create_auth_token(&mk_user("user"), secret, 3600).unwrap();
        let auth = |t: &str| format!("Bearer {t}");

        // Non-admin cannot create.
        let resp = server
            .post("/v1/admin/provider-instances")
            .add_header("Authorization", auth(&member_token))
            .json(&serde_json::json!({"name": "nim", "preset_id": "nim", "api_key_ref": "nvapi-http-secret"}))
            .await;
        assert_eq!(resp.status_code(), 403);

        // Admin creates via preset; raw key never echoed.
        let resp = server
            .post("/v1/admin/provider-instances")
            .add_header("Authorization", auth(&admin_token))
            .json(&serde_json::json!({"name": "nim", "preset_id": "nim", "api_key_ref": "nvapi-http-secret"}))
            .await;
        assert_eq!(resp.status_code(), 201, "body: {}", resp.text());
        let created: serde_json::Value = resp.json();
        assert!(!resp.text().contains("nvapi-http-secret"));
        assert_eq!(created["preset_id"].as_str().unwrap(), "nim");
        assert_eq!(created["kind"].as_str().unwrap(), "custom");
        assert!(created["api_key_configured"].as_bool().unwrap());
        let id = created["id"].as_str().unwrap().to_string();

        // Second instance for the duplicate-rename check.
        let resp = server
            .post("/v1/admin/provider-instances")
            .add_header("Authorization", auth(&admin_token))
            .json(&serde_json::json!({"name": "ollama", "base_url": "https://ollama.example.com"}))
            .await;
        assert_eq!(resp.status_code(), 201, "body: {}", resp.text());

        // Blank api_key_ref on PUT keeps the stored secret.
        let resp = server
            .put(&format!("/v1/admin/provider-instances/{id}"))
            .add_header("Authorization", auth(&admin_token))
            .json(&serde_json::json!({"api_key_ref": ""}))
            .await;
        assert_eq!(resp.status_code(), 200, "body: {}", resp.text());
        let kept: serde_json::Value = resp.json();
        assert!(kept["api_key_configured"].as_bool().unwrap());

        // Explicit null clears the secret and the preset.
        let resp = server
            .put(&format!("/v1/admin/provider-instances/{id}"))
            .add_header("Authorization", auth(&admin_token))
            .json(&serde_json::json!({"api_key_ref": null, "preset_id": null}))
            .await;
        assert_eq!(resp.status_code(), 200, "body: {}", resp.text());
        let cleared: serde_json::Value = resp.json();
        assert!(!cleared["api_key_configured"].as_bool().unwrap());
        assert!(cleared["preset_id"].is_null(), "{cleared}");

        // Renaming onto an existing name (case-insensitive) conflicts.
        let resp = server
            .put(&format!("/v1/admin/provider-instances/{id}"))
            .add_header("Authorization", auth(&admin_token))
            .json(&serde_json::json!({"name": "OLLAMA"}))
            .await;
        assert_eq!(resp.status_code(), 409, "body: {}", resp.text());

        // Delete works and a follow-up GET 404s.
        let resp = server
            .delete(&format!("/v1/admin/provider-instances/{id}"))
            .add_header("Authorization", auth(&admin_token))
            .await;
        assert_eq!(resp.status_code(), 204);
        let resp = server
            .get(&format!("/v1/admin/provider-instances/{id}"))
            .add_header("Authorization", auth(&admin_token))
            .await;
        assert_eq!(resp.status_code(), 404);
    }

    #[test]
    fn test_openapi_provider_instance_schemas_registered() {
        use crate::routes::ApiDoc;
        use utoipa::OpenApi;

        let doc = ApiDoc::openapi();
        let json = doc.to_json().expect("failed to serialize OpenAPI doc");

        // Both view schemas must be registered in components.schemas
        assert!(
            json.contains("ProviderInstanceView"),
            "ProviderInstanceView schema not found in OpenAPI doc"
        );
        assert!(
            json.contains("PublicProviderInstanceView"),
            "PublicProviderInstanceView schema not found in OpenAPI doc"
        );

        // Admin list endpoint must reference ProviderInstanceView in its response
        let doc: serde_json::Value =
            serde_json::from_str(&json).expect("OpenAPI doc must be valid JSON");
        let list_response =
            &doc["paths"]["/v1/admin/provider-instances"]["get"]["responses"]["200"];
        let list_response_str = list_response.to_string();
        assert!(
            list_response_str.contains("ProviderInstanceView"),
            "list_provider_instances response does not reference ProviderInstanceView: {list_response_str}"
        );

        // Admin get endpoint must reference ProviderInstanceView in its response
        let get_response =
            &doc["paths"]["/v1/admin/provider-instances/{id}"]["get"]["responses"]["200"];
        let get_response_str = get_response.to_string();
        assert!(
            get_response_str.contains("ProviderInstanceView"),
            "get_provider_instance response does not reference ProviderInstanceView: {get_response_str}"
        );
    }
}
