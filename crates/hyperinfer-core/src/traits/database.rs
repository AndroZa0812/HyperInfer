use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::DbError;
use crate::types::{
    CreateDeploymentRequest, Deployment, RoutingConfig, UpdateRoutingConfigRequest,
};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageSummary {
    pub total_requests: i64,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub avg_response_time_ms: f64,
}

#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Database: Clone + Send + Sync + 'static {
    async fn get_team(&self, id: &str) -> Result<Option<Team>, DbError>;
    async fn create_team(&self, name: &str, budget_cents: i64) -> Result<Team, DbError>;
    async fn get_user(&self, id: &str) -> Result<Option<User>, DbError>;
    async fn get_user_by_email(&self, email: &str) -> Result<Option<User>, DbError>;
    async fn create_user(
        &self,
        team_id: &str,
        email: &str,
        role: &str,
        password_hash: Option<String>,
    ) -> Result<User, DbError>;
    async fn update_password_hash(&self, user_id: &str, password_hash: &str)
        -> Result<(), DbError>;
    async fn count_users_by_role(&self, role: &str) -> Result<i64, DbError>;
    async fn get_api_key(&self, id: &str) -> Result<Option<ApiKey>, DbError>;
    async fn get_api_key_by_hash(&self, key_hash: &str) -> Result<Option<ApiKey>, DbError>;
    async fn create_api_key(
        &self,
        key_hash: &str,
        user_id: &str,
        team_id: &str,
        name: Option<String>,
    ) -> Result<ApiKey, DbError>;
    async fn deactivate_api_key(&self, id: &str) -> Result<ApiKey, DbError>;
    async fn get_model_alias(&self, id: &str) -> Result<Option<ModelAlias>, DbError>;
    async fn create_model_alias(
        &self,
        team_id: &str,
        alias: &str,
        target_model: &str,
        provider: &str,
    ) -> Result<ModelAlias, DbError>;
    async fn get_quota(&self, team_id: &str) -> Result<Option<Quota>, DbError>;
    async fn create_quota(
        &self,
        team_id: &str,
        rpm_limit: i32,
        tpm_limit: i32,
    ) -> Result<Quota, DbError>;
    async fn record_usage(
        &self,
        team_id: &str,
        api_key_id: &str,
        model: &str,
        input_tokens: i32,
        output_tokens: i32,
        response_time_ms: i64,
    ) -> Result<UsageLog, DbError>;

    async fn record_usage_batch(&self, entries: &[NewUsageLog]) -> Result<(), DbError> {
        for entry in entries {
            self.record_usage(
                &entry.team_id,
                &entry.api_key_id,
                &entry.model,
                entry.input_tokens,
                entry.output_tokens,
                entry.response_time_ms,
            )
            .await?;
        }
        Ok(())
    }

    // --- Deployment CRUD ---
    async fn list_deployments(
        &self,
        model: &str,
        is_active: Option<bool>,
    ) -> Result<Vec<Deployment>, DbError>;
    async fn get_deployment(&self, id: &str) -> Result<Option<Deployment>, DbError>;
    async fn create_deployment(&self, req: CreateDeploymentRequest) -> Result<Deployment, DbError>;
    async fn update_deployment(
        &self,
        id: &str,
        req: CreateDeploymentRequest,
    ) -> Result<Deployment, DbError>;
    async fn delete_deployment(&self, id: &str) -> Result<(), DbError>;

    // --- Routing Config ---
    async fn get_routing_config(&self) -> Result<Option<RoutingConfig>, DbError>;
    async fn update_routing_config(
        &self,
        req: UpdateRoutingConfigRequest,
    ) -> Result<RoutingConfig, DbError>;

    async fn ping(&self) -> Result<(), DbError>;

    // --- List operations ---
    async fn list_teams(&self) -> Result<Vec<Team>, DbError> {
        Ok(vec![])
    }

    async fn list_api_keys(&self, team_id: Option<String>) -> Result<Vec<ApiKey>, DbError> {
        let _ = team_id;
        Ok(vec![])
    }

    async fn get_usage_summary(&self, team_id: Option<String>) -> Result<UsageSummary, DbError> {
        let _ = team_id;
        Ok(UsageSummary::default())
    }

    async fn record_api_key_spend(&self, api_key_id: &str, cents: i64) -> Result<(), DbError> {
        let _ = (api_key_id, cents);
        Ok(())
    }

    async fn update_team(&self, id: &str, name: &str, budget_cents: i64) -> Result<Team, DbError> {
        let _ = (id, name, budget_cents);
        Err(DbError::NotFound)
    }

    async fn delete_team(&self, id: &str) -> Result<(), DbError> {
        let _ = id;
        Err(DbError::NotFound)
    }

    async fn list_users(&self, team_id: Option<String>) -> Result<Vec<User>, DbError> {
        let _ = team_id;
        Ok(vec![])
    }

    async fn update_user_role(&self, id: &str, role: &str) -> Result<User, DbError> {
        let _ = (id, role);
        Err(DbError::NotFound)
    }

    async fn delete_user(&self, id: &str) -> Result<(), DbError> {
        let _ = id;
        Err(DbError::NotFound)
    }

    async fn list_model_aliases(&self, team_id: &str) -> Result<Vec<ModelAlias>, DbError> {
        let _ = team_id;
        Ok(vec![])
    }

    async fn delete_model_alias(&self, id: &str) -> Result<(), DbError> {
        let _ = id;
        Err(DbError::NotFound)
    }

    async fn upsert_quota(
        &self,
        team_id: &str,
        rpm_limit: i32,
        tpm_limit: i32,
    ) -> Result<Quota, DbError> {
        self.create_quota(team_id, rpm_limit, tpm_limit).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn update_api_key_limits(
        &self,
        id: &str,
        budget_cents: Option<i64>,
        allowed_models: Option<Vec<String>>,
        rpm_limit: Option<i32>,
        tpm_limit: Option<i32>,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<ApiKey, DbError> {
        let _ = (
            id,
            budget_cents,
            allowed_models,
            rpm_limit,
            tpm_limit,
            expires_at,
        );
        Err(DbError::NotFound)
    }

    // --- Shared Cross-Repo Memory ---
    async fn create_memory(&self, req: CreateMemoryRequest) -> Result<Memory, DbError> {
        let _ = req;
        Err(DbError::NotFound)
    }

    async fn get_memory(&self, id: &str) -> Result<Option<Memory>, DbError> {
        let _ = id;
        Ok(None)
    }

    async fn list_memories(&self, filter: ListMemoriesFilter) -> Result<Vec<Memory>, DbError> {
        let _ = filter;
        Ok(vec![])
    }

    async fn search_memories(
        &self,
        req: SearchMemoriesRequest,
    ) -> Result<Vec<MemorySearchResult>, DbError> {
        let _ = req;
        Ok(vec![])
    }

    async fn update_memory(
        &self,
        id: &str,
        team_id: &str,
        req: UpdateMemoryRequest,
    ) -> Result<Memory, DbError> {
        let _ = (id, team_id, req);
        Err(DbError::NotFound)
    }

    async fn expire_memory(&self, id: &str, team_id: &str) -> Result<Memory, DbError> {
        let _ = (id, team_id);
        Err(DbError::NotFound)
    }

    async fn list_usage_logs(&self, filter: ListUsageLogsFilter) -> Result<UsageLogsPage, DbError> {
        Ok(UsageLogsPage {
            logs: Vec::new(),
            total: 0,
            limit: filter.limit,
            offset: filter.offset,
        })
    }

    async fn upsert_agent_session(
        &self,
        req: UpsertAgentSessionRequest,
    ) -> Result<AgentSession, DbError> {
        let _ = req;
        Err(DbError::NotFound)
    }

    async fn list_agent_sessions(
        &self,
        filter: ListAgentSessionsFilter,
    ) -> Result<AgentSessionsPage, DbError> {
        Ok(AgentSessionsPage {
            sessions: Vec::new(),
            total: 0,
            limit: filter.limit,
            offset: filter.offset,
        })
    }

    async fn get_agent_session(&self, id: &str) -> Result<Option<AgentSession>, DbError> {
        let _ = id;
        Ok(None)
    }

    // Gateway models
    async fn list_gateway_models(&self) -> Result<Vec<GatewayModel>, DbError> {
        Ok(vec![])
    }
    async fn get_gateway_model(&self, id: &str) -> Result<Option<GatewayModel>, DbError> {
        let _ = id;
        Ok(None)
    }
    async fn find_gateway_model_by_name_or_alias(
        &self,
        identifier: &str,
    ) -> Result<Option<GatewayModel>, DbError> {
        let _ = identifier;
        Ok(None)
    }
    async fn create_gateway_model(
        &self,
        req: CreateGatewayModelRequest,
    ) -> Result<GatewayModel, DbError> {
        let _ = req;
        Err(DbError::NotFound)
    }
    async fn update_gateway_model(
        &self,
        id: &str,
        req: UpdateGatewayModelRequest,
    ) -> Result<GatewayModel, DbError> {
        let _ = (id, req);
        Err(DbError::NotFound)
    }
    async fn delete_gateway_model(&self, id: &str) -> Result<(), DbError> {
        let _ = id;
        Err(DbError::NotFound)
    }

    // Provider instances (admin-configured upstream providers)
    async fn list_provider_instances(&self) -> Result<Vec<ProviderInstance>, DbError> {
        Ok(vec![])
    }
    async fn get_provider_instance(&self, id: &str) -> Result<Option<ProviderInstance>, DbError> {
        let _ = id;
        Ok(None)
    }
    async fn create_provider_instance(
        &self,
        req: CreateProviderInstanceRequest,
    ) -> Result<ProviderInstance, DbError> {
        let _ = req;
        Err(DbError::NotFound)
    }
    async fn update_provider_instance(
        &self,
        id: &str,
        req: UpdateProviderInstanceRequest,
    ) -> Result<ProviderInstance, DbError> {
        let _ = (id, req);
        Err(DbError::NotFound)
    }
    async fn delete_provider_instance(&self, id: &str) -> Result<(), DbError> {
        let _ = id;
        Err(DbError::NotFound)
    }

    // Model access grants
    async fn list_model_access_grants(
        &self,
        model_id: &str,
    ) -> Result<Vec<ModelAccessGrant>, DbError> {
        let _ = model_id;
        Ok(vec![])
    }
    async fn list_all_model_access_grants(&self) -> Result<Vec<ModelAccessGrant>, DbError> {
        Ok(vec![])
    }
    async fn set_model_access_grants(
        &self,
        model_id: &str,
        grants: Vec<GrantInput>,
    ) -> Result<Vec<ModelAccessGrant>, DbError> {
        let _ = (model_id, grants);
        Err(DbError::NotFound)
    }
    async fn add_model_access_grant(
        &self,
        model_id: &str,
        principal_type: &str,
        principal_id: &str,
    ) -> Result<ModelAccessGrant, DbError> {
        let _ = (model_id, principal_type, principal_id);
        Err(DbError::NotFound)
    }
    async fn remove_model_access_grant(
        &self,
        model_id: &str,
        grant_id: &str,
    ) -> Result<(), DbError> {
        let _ = (model_id, grant_id);
        Err(DbError::NotFound)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Team {
    pub id: String,
    pub name: String,
    pub budget_cents: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub team_id: String,
    pub email: String,
    pub role: String,
    #[serde(skip_serializing)]
    pub password_hash: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKey {
    pub id: String,
    #[serde(default, skip_serializing)]
    pub key_hash: String,
    pub user_id: String,
    pub team_id: String,
    pub name: Option<String>,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub budget_cents: Option<i64>,
    #[serde(default)]
    pub spent_cents: i64,
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub rpm_limit: Option<i32>,
    #[serde(default)]
    pub tpm_limit: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelAlias {
    pub id: String,
    pub team_id: String,
    pub alias: String,
    pub target_model: String,
    pub provider: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Quota {
    pub id: String,
    pub team_id: String,
    pub rpm_limit: i32,
    pub tpm_limit: i32,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewUsageLog {
    pub team_id: String,
    pub api_key_id: String,
    pub model: String,
    pub input_tokens: i32,
    pub output_tokens: i32,
    pub response_time_ms: i64,
}

fn default_status_code() -> i16 {
    200
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageLog {
    pub id: String,
    pub team_id: String,
    pub api_key_id: String,
    pub model: String,
    pub input_tokens: i32,
    pub output_tokens: i32,
    pub response_time_ms: i64,
    pub recorded_at: DateTime<Utc>,
    #[serde(default = "default_status_code")]
    pub status_code: i16,
    #[serde(default)]
    pub cached_input_tokens: i32,
    #[serde(default)]
    pub reasoning_tokens: i32,
    #[serde(default)]
    pub cost_cents: f64,
    #[serde(default)]
    pub cache_hit: bool,
    #[serde(default)]
    pub failover_used: bool,
    #[serde(default)]
    pub deployment_name: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
}

impl Default for UsageLog {
    fn default() -> Self {
        Self {
            id: String::new(),
            team_id: String::new(),
            api_key_id: String::new(),
            model: String::new(),
            input_tokens: 0,
            output_tokens: 0,
            response_time_ms: 0,
            recorded_at: Utc::now(),
            status_code: 200,
            cached_input_tokens: 0,
            reasoning_tokens: 0,
            cost_cents: 0.0,
            cache_hit: false,
            failover_used: false,
            deployment_name: None,
            stop_reason: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListUsageLogsFilter {
    pub team_id: Option<String>,
    pub api_key_id: Option<String>,
    pub model: Option<String>,
    pub status_code: Option<i16>,
    pub cache_hit: Option<bool>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageLogsPage {
    pub logs: Vec<UsageLog>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub team_id: String,
    pub user_id: String,
    pub repo_id: Option<String>,
    pub scope: String,
    pub content: String,
    pub tags: Vec<String>,
    pub status: String,
    pub valid_from: DateTime<Utc>,
    pub valid_to: Option<DateTime<Utc>>,
    pub superseded_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateMemoryRequest {
    pub team_id: String,
    pub user_id: String,
    pub repo_id: Option<String>,
    pub scope: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub status: String,
    #[serde(default)]
    pub supersedes_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpdateMemoryRequest {
    pub content: Option<String>,
    pub tags: Option<Vec<String>>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListMemoriesFilter {
    pub team_id: String,
    pub user_id: Option<String>,
    pub scope: Option<String>,
    pub repo_id: Option<String>,
    pub tag: Option<String>,
    pub status: Option<String>,
    pub include_expired: bool,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchMemoriesRequest {
    pub team_id: String,
    pub user_id: Option<String>,
    pub query: String,
    pub scope: Option<String>,
    pub repo_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub limit: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySearchResult {
    pub memory: Memory,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpToolCallSummary {
    pub server: String,
    pub tool: String,
    pub count: i32,
    #[serde(default)]
    pub avg_latency_ms: i64,
    #[serde(default)]
    pub errors: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TrajectoryEvent {
    pub step: i32,
    pub timestamp: DateTime<Utc>,
    pub kind: String,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub mcp_server: Option<String>,
    #[serde(default)]
    pub tokens: Option<i64>,
    #[serde(default)]
    pub latency_ms: Option<i64>,
    #[serde(default)]
    pub cache_hit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub id: String,
    pub session_key: String,
    pub team_id: String,
    pub user_id: Option<String>,
    pub api_key_id: Option<String>,
    pub agent_name: String,
    pub model: String,
    pub status: String,
    pub title: Option<String>,
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cost_cents: f64,
    pub cache_savings_cents: f64,
    pub cache_hits: i32,
    pub total_latency_ms: i64,
    #[serde(default)]
    pub mcp_tool_calls: Vec<McpToolCallSummary>,
    #[serde(default)]
    pub trajectory: Vec<TrajectoryEvent>,
    pub started_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertAgentSessionRequest {
    pub session_key: String,
    pub team_id: String,
    pub user_id: Option<String>,
    pub api_key_id: Option<String>,
    pub agent_name: String,
    pub model: String,
    pub status: String,
    pub title: Option<String>,
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cost_cents: f64,
    pub cache_savings_cents: f64,
    pub cache_hits: i32,
    pub total_latency_ms: i64,
    pub mcp_tool_calls: Vec<McpToolCallSummary>,
    pub trajectory: Vec<TrajectoryEvent>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListAgentSessionsFilter {
    pub team_id: Option<String>,
    pub user_id: Option<String>,
    pub api_key_id: Option<String>,
    pub status: Option<String>,
    pub model: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSessionsPage {
    pub sessions: Vec<AgentSession>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

fn default_visibility() -> String {
    "public".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayModel {
    pub id: String,
    pub name: String,
    pub display_name: Option<String>,
    pub target_model: String,
    pub provider: String,
    pub visibility: String,
    pub is_active: bool,
    #[serde(default)]
    pub deployment_ids: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelAccessGrant {
    pub id: String,
    pub model_id: String,
    pub principal_type: String,
    pub principal_id: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantInput {
    pub principal_type: String,
    pub principal_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateGatewayModelRequest {
    pub name: String,
    pub display_name: Option<String>,
    pub target_model: String,
    pub provider: String,
    #[serde(default = "default_visibility")]
    pub visibility: String,
    #[serde(default = "default_true")]
    pub is_active: bool,
    #[serde(default)]
    pub deployment_ids: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub description: Option<String>,
}

fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateGatewayModelRequest {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub display_name: Option<Option<String>>,
    pub target_model: Option<String>,
    pub provider: Option<String>,
    pub visibility: Option<String>,
    pub is_active: Option<bool>,
    pub deployment_ids: Option<Vec<String>>,
    pub aliases: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub description: Option<Option<String>>,
}

/// One admin-configured upstream provider instance (persisted server-side;
/// the unit the dashboard manages and deployments may reference).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderInstance {
    pub id: String,
    pub name: String,
    pub preset_id: Option<String>,
    /// Coarse category: `local` | `gateway` | `custom`.
    pub kind: String,
    /// `$VAR` / `env:VAR` reference or a literal key; never serialized.
    #[serde(skip_serializing)]
    pub api_key_ref: Option<String>,
    pub base_url: String,
    /// Extra upstream request headers (e.g. `x-opencode-session`).
    pub headers: Option<serde_json::Value>,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Input payload for creating a provider instance. `preset_id` prefills
/// kind/base_url/required headers server-side when those are absent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProviderInstanceRequest {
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

/// Input payload for updating a provider instance.
///
/// `api_key_ref`/`headers` use double-option semantics: omitted (`None`)
/// keeps the stored value, explicit `null` (`Some(None)`) clears it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateProviderInstanceRequest {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub preset_id: Option<Option<String>>,
    pub kind: Option<String>,
    pub base_url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub api_key_ref: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_some")]
    pub headers: Option<Option<serde_json::Value>>,
    pub is_active: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_provider_instance_never_serializes_api_key_ref() {
        let instance = ProviderInstance {
            id: "00000000-0000-0000-0000-000000000001".to_string(),
            name: "nim".to_string(),
            preset_id: Some("nim".to_string()),
            kind: "custom".to_string(),
            api_key_ref: Some("nvapi-super-secret".to_string()),
            base_url: "https://integrate.api.nvidia.com/v1".to_string(),
            headers: None,
            is_active: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let json = serde_json::to_string(&instance).unwrap();
        assert!(!json.contains("nvapi-super-secret"), "{json}");
        assert!(!json.contains("api_key_ref"), "{json}");
    }

    #[test]
    fn test_update_provider_instance_request_distinguishes_omitted_from_null() {
        let omitted: UpdateProviderInstanceRequest =
            serde_json::from_str(r#"{"name":"x"}"#).unwrap();
        assert_eq!(omitted.api_key_ref, None);
        assert_eq!(omitted.headers, None);

        let cleared: UpdateProviderInstanceRequest =
            serde_json::from_str(r#"{"api_key_ref":null,"headers":null}"#).unwrap();
        assert_eq!(cleared.api_key_ref, Some(None));
        assert_eq!(cleared.headers, Some(None));

        let set: UpdateProviderInstanceRequest =
            serde_json::from_str(r#"{"api_key_ref":"env:NVIDIA_API_KEY"}"#).unwrap();
        assert_eq!(
            set.api_key_ref,
            Some(Some("env:NVIDIA_API_KEY".to_string()))
        );

        // preset_id follows the same omitted-vs-null contract (clearable).
        assert_eq!(omitted.preset_id, None);
        let cleared_preset: UpdateProviderInstanceRequest =
            serde_json::from_str(r#"{"preset_id":null}"#).unwrap();
        assert_eq!(cleared_preset.preset_id, Some(None));
    }
}
