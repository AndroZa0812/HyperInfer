use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::Utc;
use hyperinfer_core::{
    ApiKey, CreateDeploymentRequest, CreateGatewayModelRequest, CreateMemoryRequest,
    CreateProviderInstanceRequest, Database, DbError, Deployment, GatewayModel, GrantInput,
    ListMemoriesFilter, Memory, MemorySearchResult, ModelAccessGrant, ModelAlias, ProviderInstance,
    Quota, RoutingConfig, SearchMemoriesRequest, Team, UpdateGatewayModelRequest,
    UpdateMemoryRequest, UpdateProviderInstanceRequest, UpdateRoutingConfigRequest, UsageLog,
    UsageSummary, User,
};
use uuid::Uuid;

#[derive(Default)]
struct MemoryStore {
    teams: Vec<Team>,
    users: Vec<User>,
    api_keys: Vec<ApiKey>,
    model_aliases: Vec<ModelAlias>,
    quotas: Vec<Quota>,
    usage_logs: Vec<UsageLog>,
    deployments: Vec<Deployment>,
    routing_config: Option<RoutingConfig>,
    memories: Vec<Memory>,
    agent_sessions: Vec<hyperinfer_core::AgentSession>,
    gateway_models: Vec<GatewayModel>,
    model_access_grants: Vec<ModelAccessGrant>,
    providers: Vec<ProviderInstance>,
}

#[derive(Clone, Default)]
pub struct InMemoryDb {
    store: Arc<RwLock<MemoryStore>>,
}

impl InMemoryDb {
    pub fn new() -> Self {
        Self::default()
    }
}

fn validate_provider_kind(kind: Option<&str>) -> Result<(), DbError> {
    match kind {
        None | Some("local") | Some("gateway") | Some("custom") => Ok(()),
        Some(other) => Err(DbError::ValidationError(format!(
            "kind must be 'local', 'gateway', or 'custom', got '{other}'"
        ))),
    }
}

#[async_trait]
impl Database for InMemoryDb {
    async fn get_team(&self, id: &str) -> Result<Option<Team>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.teams.iter().find(|t| t.id == id).cloned())
    }

    async fn create_team(&self, name: &str, budget_cents: i64) -> Result<Team, DbError> {
        let mut store = self.store.write().unwrap();
        if store.teams.iter().any(|t| t.name == name) {
            return Err(DbError::UniqueViolation(format!("team name: {name}")));
        }
        let now = Utc::now();
        let team = Team {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            budget_cents,
            created_at: now,
            updated_at: now,
        };
        store.teams.push(team.clone());
        Ok(team)
    }

    async fn get_user(&self, id: &str) -> Result<Option<User>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.users.iter().find(|u| u.id == id).cloned())
    }

    async fn get_user_by_email(&self, email: &str) -> Result<Option<User>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.users.iter().find(|u| u.email == email).cloned())
    }

    async fn create_user(
        &self,
        team_id: &str,
        email: &str,
        role: &str,
        password_hash: Option<String>,
    ) -> Result<User, DbError> {
        let mut store = self.store.write().unwrap();
        if store.users.iter().any(|u| u.email == email) {
            return Err(DbError::UniqueViolation(format!("email: {email}")));
        }
        let user = User {
            id: Uuid::new_v4().to_string(),
            team_id: team_id.to_string(),
            email: email.to_string(),
            role: role.to_string(),
            password_hash,
            created_at: Utc::now(),
        };
        store.users.push(user.clone());
        Ok(user)
    }

    async fn update_password_hash(
        &self,
        user_id: &str,
        password_hash: &str,
    ) -> Result<(), DbError> {
        let mut store = self.store.write().unwrap();
        let user = store
            .users
            .iter_mut()
            .find(|u| u.id == user_id)
            .ok_or(DbError::NotFound)?;
        user.password_hash = Some(password_hash.to_string());
        Ok(())
    }

    async fn count_users_by_role(&self, role: &str) -> Result<i64, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.users.iter().filter(|u| u.role == role).count() as i64)
    }

    async fn get_api_key(&self, id: &str) -> Result<Option<ApiKey>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.api_keys.iter().find(|k| k.id == id).cloned())
    }

    async fn get_api_key_by_hash(&self, key_hash: &str) -> Result<Option<ApiKey>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store
            .api_keys
            .iter()
            .find(|k| k.key_hash == key_hash)
            .cloned())
    }

    async fn create_api_key(
        &self,
        key_hash: &str,
        user_id: &str,
        team_id: &str,
        name: Option<String>,
    ) -> Result<ApiKey, DbError> {
        let mut store = self.store.write().unwrap();
        let key = ApiKey {
            id: Uuid::new_v4().to_string(),
            key_hash: key_hash.to_string(),
            user_id: user_id.to_string(),
            team_id: team_id.to_string(),
            name,
            is_active: true,
            created_at: Utc::now(),
            expires_at: None,
            budget_cents: None,
            spent_cents: 0,
            allowed_models: None,
            rpm_limit: None,
            tpm_limit: None,
        };
        store.api_keys.push(key.clone());
        Ok(key)
    }

    async fn deactivate_api_key(&self, id: &str) -> Result<ApiKey, DbError> {
        let mut store = self.store.write().unwrap();
        let key = store
            .api_keys
            .iter_mut()
            .find(|k| k.id == id)
            .ok_or(DbError::NotFound)?;
        key.is_active = false;
        Ok(key.clone())
    }

    #[allow(clippy::too_many_arguments)]
    async fn update_api_key_limits(
        &self,
        id: &str,
        budget_cents: Option<i64>,
        allowed_models: Option<Vec<String>>,
        rpm_limit: Option<i32>,
        tpm_limit: Option<i32>,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> Result<ApiKey, DbError> {
        let mut store = self.store.write().unwrap();
        let key = store
            .api_keys
            .iter_mut()
            .find(|k| k.id == id)
            .ok_or(DbError::NotFound)?;
        key.budget_cents = budget_cents;
        key.allowed_models = allowed_models;
        key.rpm_limit = rpm_limit;
        key.tpm_limit = tpm_limit;
        key.expires_at = expires_at;
        Ok(key.clone())
    }

    async fn get_model_alias(&self, id: &str) -> Result<Option<ModelAlias>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.model_aliases.iter().find(|a| a.id == id).cloned())
    }

    async fn create_model_alias(
        &self,
        team_id: &str,
        alias: &str,
        target_model: &str,
        provider: &str,
    ) -> Result<ModelAlias, DbError> {
        let mut store = self.store.write().unwrap();
        let ma = ModelAlias {
            id: Uuid::new_v4().to_string(),
            team_id: team_id.to_string(),
            alias: alias.to_string(),
            target_model: target_model.to_string(),
            provider: provider.to_string(),
            created_at: Utc::now(),
        };
        store.model_aliases.push(ma.clone());
        Ok(ma)
    }

    async fn get_quota(&self, team_id: &str) -> Result<Option<Quota>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.quotas.iter().find(|q| q.team_id == team_id).cloned())
    }

    async fn create_quota(
        &self,
        team_id: &str,
        rpm_limit: i32,
        tpm_limit: i32,
    ) -> Result<Quota, DbError> {
        let mut store = self.store.write().unwrap();
        if let Some(pos) = store.quotas.iter().position(|q| q.team_id == team_id) {
            store.quotas[pos].rpm_limit = rpm_limit;
            store.quotas[pos].tpm_limit = tpm_limit;
            store.quotas[pos].updated_at = Utc::now();
            return Ok(store.quotas[pos].clone());
        }
        let quota = Quota {
            id: Uuid::new_v4().to_string(),
            team_id: team_id.to_string(),
            rpm_limit,
            tpm_limit,
            updated_at: Utc::now(),
        };
        store.quotas.push(quota.clone());
        Ok(quota)
    }

    async fn record_usage(
        &self,
        team_id: &str,
        api_key_id: &str,
        model: &str,
        input_tokens: i32,
        output_tokens: i32,
        response_time_ms: i64,
    ) -> Result<UsageLog, DbError> {
        let mut store = self.store.write().unwrap();
        let log = UsageLog {
            id: Uuid::new_v4().to_string(),
            team_id: team_id.to_string(),
            api_key_id: api_key_id.to_string(),
            model: model.to_string(),
            input_tokens,
            output_tokens,
            response_time_ms,
            recorded_at: Utc::now(),
            status_code: 200,
            cached_input_tokens: 0,
            reasoning_tokens: 0,
            cost_cents: 0.0,
            cache_hit: false,
            failover_used: false,
            deployment_name: None,
            stop_reason: None,
        };
        store.usage_logs.push(log.clone());
        Ok(log)
    }

    async fn list_deployments(
        &self,
        model: &str,
        is_active: Option<bool>,
    ) -> Result<Vec<Deployment>, DbError> {
        let store = self.store.read().unwrap();
        let mut result = store.deployments.clone();
        if !model.is_empty() {
            result.retain(|d| d.model == model);
        }
        if let Some(flag) = is_active {
            result.retain(|d| d.is_active == flag);
        }
        Ok(result)
    }

    async fn get_deployment(&self, id: &str) -> Result<Option<Deployment>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.deployments.iter().find(|d| d.id == id).cloned())
    }

    async fn create_deployment(&self, req: CreateDeploymentRequest) -> Result<Deployment, DbError> {
        let mut store = self.store.write().unwrap();
        let now = Utc::now();
        let deployment = Deployment {
            id: Uuid::new_v4().to_string(),
            name: req.name,
            provider: req.provider,
            model: req.model,
            api_key_ref: req.api_key_ref.unwrap_or_default(),
            base_url: req.base_url,
            is_active: req.is_active,
            weight: req.weight as u32,
            priority: req.priority as u32,
            max_tpm: req.max_tpm.map(|v| v as u32),
            max_rpm: req.max_rpm.map(|v| v as u32),
            cost_per_1k_input_tokens: req.cost_per_1k_input_tokens,
            cost_per_1k_output_tokens: req.cost_per_1k_output_tokens,
            metadata: req.metadata.unwrap_or(serde_json::Value::Null),
            sort_order: req.sort_order.unwrap_or(0) as u32,
            created_at: now,
            updated_at: now,
        };
        store.deployments.push(deployment.clone());
        Ok(deployment)
    }

    async fn update_deployment(
        &self,
        id: &str,
        req: CreateDeploymentRequest,
    ) -> Result<Deployment, DbError> {
        let mut store = self.store.write().unwrap();
        let dep = store
            .deployments
            .iter_mut()
            .find(|d| d.id == id)
            .ok_or(DbError::NotFound)?;
        dep.name = req.name;
        dep.provider = req.provider;
        dep.model = req.model;
        dep.api_key_ref = req.api_key_ref.unwrap_or_default();
        dep.base_url = req.base_url;
        dep.is_active = req.is_active;
        dep.weight = req.weight as u32;
        dep.priority = req.priority as u32;
        dep.max_tpm = req.max_tpm.map(|v| v as u32);
        dep.max_rpm = req.max_rpm.map(|v| v as u32);
        dep.cost_per_1k_input_tokens = req.cost_per_1k_input_tokens;
        dep.cost_per_1k_output_tokens = req.cost_per_1k_output_tokens;
        dep.metadata = req.metadata.unwrap_or(serde_json::Value::Null);
        dep.sort_order = req.sort_order.unwrap_or(0) as u32;
        dep.updated_at = Utc::now();
        Ok(dep.clone())
    }

    async fn delete_deployment(&self, id: &str) -> Result<(), DbError> {
        let mut store = self.store.write().unwrap();
        let pos = store
            .deployments
            .iter()
            .position(|d| d.id == id)
            .ok_or(DbError::NotFound)?;
        store.deployments.remove(pos);
        Ok(())
    }

    async fn get_routing_config(&self) -> Result<Option<RoutingConfig>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.routing_config.clone())
    }

    async fn update_routing_config(
        &self,
        req: UpdateRoutingConfigRequest,
    ) -> Result<RoutingConfig, DbError> {
        let mut store = self.store.write().unwrap();
        let existing = store.routing_config.as_ref();
        let config = RoutingConfig {
            strategy: req
                .strategy
                .or_else(|| existing.map(|c| c.strategy.clone()))
                .unwrap_or_default(),
            strategy_params: req
                .strategy_params
                .or_else(|| existing.map(|c| c.strategy_params.clone()))
                .unwrap_or(serde_json::Value::Null),
            fallback_config: req
                .fallback_config
                .or_else(|| existing.map(|c| c.fallback_config.clone()))
                .unwrap_or(serde_json::Value::Null),
            routing_groups: req
                .routing_groups
                .or_else(|| existing.map(|c| c.routing_groups.clone()))
                .unwrap_or(serde_json::Value::Null),
            updated_at: Utc::now(),
        };
        store.routing_config = Some(config.clone());
        Ok(config)
    }

    async fn ping(&self) -> Result<(), DbError> {
        Ok(())
    }

    async fn list_teams(&self) -> Result<Vec<Team>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.teams.clone())
    }

    async fn list_api_keys(&self, team_id: Option<String>) -> Result<Vec<ApiKey>, DbError> {
        let store = self.store.read().unwrap();
        match team_id {
            Some(tid) => Ok(store
                .api_keys
                .iter()
                .filter(|k| k.team_id == tid)
                .cloned()
                .collect()),
            None => Ok(store.api_keys.clone()),
        }
    }

    async fn get_usage_summary(&self, team_id: Option<String>) -> Result<UsageSummary, DbError> {
        let store = self.store.read().unwrap();
        let logs: Vec<&UsageLog> = match team_id {
            Some(tid) => store
                .usage_logs
                .iter()
                .filter(|l| l.team_id == tid)
                .collect(),
            None => store.usage_logs.iter().collect(),
        };
        let total_requests = logs.len() as i64;
        let total_input_tokens: i64 = logs.iter().map(|l| l.input_tokens as i64).sum();
        let total_output_tokens: i64 = logs.iter().map(|l| l.output_tokens as i64).sum();
        let avg_response_time_ms = if logs.is_empty() {
            0.0
        } else {
            let sum: i64 = logs.iter().map(|l| l.response_time_ms).sum();
            (sum as f64) / (logs.len() as f64)
        };
        Ok(UsageSummary {
            total_requests,
            total_input_tokens,
            total_output_tokens,
            avg_response_time_ms,
        })
    }

    async fn create_memory(&self, req: CreateMemoryRequest) -> Result<Memory, DbError> {
        let mut store = self.store.write().unwrap();
        let now = Utc::now();
        let new_id = Uuid::new_v4().to_string();

        if let Some(ref old_id) = req.supersedes_id {
            let old = store
                .memories
                .iter_mut()
                .find(|m| m.id == *old_id && m.team_id == req.team_id && m.valid_to.is_none())
                .ok_or(DbError::NotFound)?;
            old.valid_to = Some(now);
            old.status = "expired".to_string();
            old.superseded_by = Some(new_id.clone());
            old.updated_at = now;
        }

        let memory = Memory {
            id: new_id,
            team_id: req.team_id,
            user_id: req.user_id,
            repo_id: req.repo_id,
            scope: req.scope,
            content: req.content,
            tags: req.tags,
            status: req.status,
            valid_from: now,
            valid_to: None,
            superseded_by: None,
            created_at: now,
            updated_at: now,
        };
        store.memories.push(memory.clone());
        Ok(memory)
    }

    async fn get_memory(&self, id: &str) -> Result<Option<Memory>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.memories.iter().find(|m| m.id == id).cloned())
    }

    async fn list_memories(&self, filter: ListMemoriesFilter) -> Result<Vec<Memory>, DbError> {
        let store = self.store.read().unwrap();
        let mut results: Vec<Memory> = store
            .memories
            .iter()
            .filter(|m| m.team_id == filter.team_id)
            .filter(|m| {
                filter
                    .user_id
                    .as_deref()
                    .is_none_or(|uid| m.scope != "user" || m.user_id == uid)
            })
            .filter(|m| filter.scope.as_deref().is_none_or(|s| m.scope == s))
            .filter(|m| {
                filter
                    .repo_id
                    .as_deref()
                    .is_none_or(|r| m.repo_id.as_deref() == Some(r))
            })
            .filter(|m| {
                filter
                    .tag
                    .as_deref()
                    .is_none_or(|t| m.tags.iter().any(|mt| mt == t))
            })
            .filter(|m| filter.status.as_deref().is_none_or(|s| m.status == s))
            .filter(|m| filter.include_expired || (m.valid_to.is_none() && m.status != "expired"))
            .cloned()
            .collect();

        results.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
        let offset = filter.offset.max(0) as usize;
        let limit = filter.limit.max(0) as usize;
        Ok(results.into_iter().skip(offset).take(limit).collect())
    }

    async fn search_memories(
        &self,
        req: SearchMemoriesRequest,
    ) -> Result<Vec<MemorySearchResult>, DbError> {
        let store = self.store.read().unwrap();
        let query_terms: Vec<String> = req
            .query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .map(|t| t.to_lowercase())
            .collect();

        if query_terms.is_empty() {
            return Ok(vec![]);
        }

        let mut scored: Vec<MemorySearchResult> = store
            .memories
            .iter()
            .filter(|m| m.team_id == req.team_id)
            .filter(|m| m.valid_to.is_none() && m.status == "active")
            .filter(|m| {
                req.user_id
                    .as_deref()
                    .is_none_or(|uid| m.scope != "user" || m.user_id == uid)
            })
            .filter(|m| req.scope.as_deref().is_none_or(|s| m.scope == s))
            .filter(|m| {
                req.repo_id
                    .as_deref()
                    .is_none_or(|r| m.repo_id.as_deref() == Some(r))
            })
            .filter(|m| {
                req.tags.is_empty()
                    || req
                        .tags
                        .iter()
                        .all(|t| m.tags.iter().any(|mt| mt.eq_ignore_ascii_case(t)))
            })
            .filter_map(|m| {
                let haystack = format!("{} {}", m.content, m.tags.join(" ")).to_lowercase();
                let mut matches = 0usize;
                let mut total_hits = 0usize;
                for term in &query_terms {
                    let count = haystack.matches(term.as_str()).count();
                    if count > 0 {
                        matches += 1;
                        total_hits += count;
                    }
                }
                if matches == 0 {
                    return None;
                }
                let coverage = (matches as f64) / (query_terms.len() as f64);
                let tf_bonus = (total_hits as f64) * 0.1;
                Some(MemorySearchResult {
                    memory: m.clone(),
                    score: coverage + tf_bonus,
                })
            })
            .collect();

        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.memory.updated_at.cmp(&a.memory.updated_at))
        });
        scored.truncate(req.limit.max(0) as usize);
        Ok(scored)
    }

    async fn update_memory(
        &self,
        id: &str,
        team_id: &str,
        req: UpdateMemoryRequest,
    ) -> Result<Memory, DbError> {
        let mut store = self.store.write().unwrap();
        let now = Utc::now();
        let mem = store
            .memories
            .iter_mut()
            .find(|m| m.id == id && m.team_id == team_id)
            .ok_or(DbError::NotFound)?;

        if let Some(content) = req.content {
            mem.content = content;
        }
        if let Some(tags) = req.tags {
            mem.tags = tags;
        }
        if let Some(status) = req.status {
            if status == "expired" && mem.valid_to.is_none() {
                mem.valid_to = Some(now);
            } else if status == "active" {
                mem.valid_to = None;
            }
            mem.status = status;
        }
        mem.updated_at = now;
        Ok(mem.clone())
    }

    async fn expire_memory(&self, id: &str, team_id: &str) -> Result<Memory, DbError> {
        let mut store = self.store.write().unwrap();
        let now = Utc::now();
        let mem = store
            .memories
            .iter_mut()
            .find(|m| m.id == id && m.team_id == team_id)
            .ok_or(DbError::NotFound)?;

        mem.status = "expired".to_string();
        if mem.valid_to.is_none() {
            mem.valid_to = Some(now);
        }
        mem.updated_at = now;
        Ok(mem.clone())
    }

    async fn list_usage_logs(
        &self,
        filter: hyperinfer_core::ListUsageLogsFilter,
    ) -> Result<hyperinfer_core::UsageLogsPage, DbError> {
        let store = self.store.read().unwrap();
        let limit = filter.limit.clamp(1, 200);
        let offset = filter.offset.max(0);

        let mut matched: Vec<UsageLog> = store
            .usage_logs
            .iter()
            .filter(|l| {
                if let Some(ref tid) = filter.team_id {
                    if &l.team_id != tid {
                        return false;
                    }
                }
                if let Some(ref kid) = filter.api_key_id {
                    if &l.api_key_id != kid {
                        return false;
                    }
                }
                if let Some(ref model) = filter.model {
                    if !l.model.to_lowercase().contains(&model.to_lowercase()) {
                        return false;
                    }
                }
                if let Some(code) = filter.status_code {
                    if l.status_code != code {
                        return false;
                    }
                }
                if let Some(hit) = filter.cache_hit {
                    if l.cache_hit != hit {
                        return false;
                    }
                }
                if let Some(from) = filter.from {
                    if l.recorded_at < from {
                        return false;
                    }
                }
                if let Some(to) = filter.to {
                    if l.recorded_at > to {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();

        matched.sort_by_key(|b| std::cmp::Reverse(b.recorded_at));
        let total = matched.len() as i64;
        let logs = matched
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();

        Ok(hyperinfer_core::UsageLogsPage {
            logs,
            total,
            limit,
            offset,
        })
    }

    async fn upsert_agent_session(
        &self,
        req: hyperinfer_core::UpsertAgentSessionRequest,
    ) -> Result<hyperinfer_core::AgentSession, DbError> {
        let mut store = self.store.write().unwrap();
        if let Some(existing) = store
            .agent_sessions
            .iter_mut()
            .find(|s| s.team_id == req.team_id && s.session_key == req.session_key)
        {
            if req.user_id.is_some() {
                existing.user_id = req.user_id;
            }
            if req.api_key_id.is_some() {
                existing.api_key_id = req.api_key_id;
            }
            existing.agent_name = req.agent_name;
            existing.model = req.model;
            existing.status = req.status;
            if req.title.is_some() {
                existing.title = req.title;
            }
            existing.input_tokens = req.input_tokens;
            existing.cached_input_tokens = req.cached_input_tokens;
            existing.output_tokens = req.output_tokens;
            existing.reasoning_tokens = req.reasoning_tokens;
            existing.cost_cents = req.cost_cents;
            existing.cache_savings_cents = req.cache_savings_cents;
            existing.cache_hits = req.cache_hits;
            existing.total_latency_ms = req.total_latency_ms;
            existing.mcp_tool_calls = req.mcp_tool_calls;
            existing.trajectory = req.trajectory;
            existing.ended_at = req.ended_at;
            return Ok(existing.clone());
        }

        let session = hyperinfer_core::AgentSession {
            id: Uuid::new_v4().to_string(),
            session_key: req.session_key,
            team_id: req.team_id,
            user_id: req.user_id,
            api_key_id: req.api_key_id,
            agent_name: req.agent_name,
            model: req.model,
            status: req.status,
            title: req.title,
            input_tokens: req.input_tokens,
            cached_input_tokens: req.cached_input_tokens,
            output_tokens: req.output_tokens,
            reasoning_tokens: req.reasoning_tokens,
            cost_cents: req.cost_cents,
            cache_savings_cents: req.cache_savings_cents,
            cache_hits: req.cache_hits,
            total_latency_ms: req.total_latency_ms,
            mcp_tool_calls: req.mcp_tool_calls,
            trajectory: req.trajectory,
            started_at: req.started_at.unwrap_or_else(Utc::now),
            ended_at: req.ended_at,
        };
        store.agent_sessions.push(session.clone());
        Ok(session)
    }

    async fn list_agent_sessions(
        &self,
        filter: hyperinfer_core::ListAgentSessionsFilter,
    ) -> Result<hyperinfer_core::AgentSessionsPage, DbError> {
        let store = self.store.read().unwrap();
        let limit = filter.limit.clamp(1, 200);
        let offset = filter.offset.max(0);

        let mut matched: Vec<hyperinfer_core::AgentSession> = store
            .agent_sessions
            .iter()
            .filter(|s| {
                if let Some(ref tid) = filter.team_id {
                    if &s.team_id != tid {
                        return false;
                    }
                }
                if let Some(ref uid) = filter.user_id {
                    if s.user_id.as_deref() != Some(uid.as_str()) {
                        return false;
                    }
                }
                if let Some(ref kid) = filter.api_key_id {
                    if s.api_key_id.as_deref() != Some(kid.as_str()) {
                        return false;
                    }
                }
                if let Some(ref st) = filter.status {
                    if &s.status != st {
                        return false;
                    }
                }
                if let Some(ref model) = filter.model {
                    if !s.model.to_lowercase().contains(&model.to_lowercase()) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .map(|mut s| {
                s.trajectory.clear();
                s
            })
            .collect();

        matched.sort_by_key(|s| std::cmp::Reverse(s.started_at));
        let total = matched.len() as i64;
        let sessions = matched
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect();

        Ok(hyperinfer_core::AgentSessionsPage {
            sessions,
            total,
            limit,
            offset,
        })
    }

    async fn get_agent_session(
        &self,
        id: &str,
    ) -> Result<Option<hyperinfer_core::AgentSession>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.agent_sessions.iter().find(|s| s.id == id).cloned())
    }

    async fn list_gateway_models(&self) -> Result<Vec<GatewayModel>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.gateway_models.clone())
    }

    async fn get_gateway_model(&self, id: &str) -> Result<Option<GatewayModel>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.gateway_models.iter().find(|m| m.id == id).cloned())
    }

    async fn find_gateway_model_by_name_or_alias(
        &self,
        identifier: &str,
    ) -> Result<Option<GatewayModel>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store
            .gateway_models
            .iter()
            .find(|m| m.name == identifier || m.aliases.iter().any(|a| a == identifier))
            .cloned())
    }

    async fn create_gateway_model(
        &self,
        req: CreateGatewayModelRequest,
    ) -> Result<GatewayModel, DbError> {
        if req.visibility != "public" && req.visibility != "restricted" {
            return Err(DbError::ValidationError(
                "visibility must be 'public' or 'restricted'".to_string(),
            ));
        }
        let mut store = self.store.write().unwrap();
        if store.gateway_models.iter().any(|m| m.name == req.name) {
            return Err(DbError::UniqueViolation(format!(
                "gateway model name: {}",
                req.name
            )));
        }
        let now = Utc::now();
        let model = GatewayModel {
            id: Uuid::new_v4().to_string(),
            name: req.name,
            display_name: req.display_name,
            target_model: req.target_model,
            provider: req.provider,
            visibility: req.visibility,
            is_active: req.is_active,
            deployment_ids: req.deployment_ids,
            aliases: req.aliases,
            description: req.description,
            created_at: now,
            updated_at: now,
        };
        store.gateway_models.push(model.clone());
        Ok(model)
    }

    async fn update_gateway_model(
        &self,
        id: &str,
        req: UpdateGatewayModelRequest,
    ) -> Result<GatewayModel, DbError> {
        if let Some(ref vis) = req.visibility {
            if vis != "public" && vis != "restricted" {
                return Err(DbError::ValidationError(
                    "visibility must be 'public' or 'restricted'".to_string(),
                ));
            }
        }
        let mut store = self.store.write().unwrap();
        let idx = store
            .gateway_models
            .iter()
            .position(|m| m.id == id)
            .ok_or(DbError::NotFound)?;
        if let Some(name) = req.name {
            if store
                .gateway_models
                .iter()
                .any(|m| m.name == name && m.id != id)
            {
                return Err(DbError::UniqueViolation(format!(
                    "gateway model name: {}",
                    name
                )));
            }
            store.gateway_models[idx].name = name;
        }
        let model = &mut store.gateway_models[idx];
        if let Some(display_name) = req.display_name {
            model.display_name = display_name;
        }
        if let Some(target_model) = req.target_model {
            model.target_model = target_model;
        }
        if let Some(provider) = req.provider {
            model.provider = provider;
        }
        if let Some(visibility) = req.visibility {
            model.visibility = visibility;
        }
        if let Some(is_active) = req.is_active {
            model.is_active = is_active;
        }
        if let Some(deployment_ids) = req.deployment_ids {
            model.deployment_ids = deployment_ids;
        }
        if let Some(aliases) = req.aliases {
            model.aliases = aliases;
        }
        if let Some(description) = req.description {
            model.description = description;
        }
        model.updated_at = Utc::now();
        Ok(model.clone())
    }

    async fn delete_gateway_model(&self, id: &str) -> Result<(), DbError> {
        let mut store = self.store.write().unwrap();
        let idx = store
            .gateway_models
            .iter()
            .position(|m| m.id == id)
            .ok_or(DbError::NotFound)?;
        store.gateway_models.remove(idx);
        // Cascade delete grants
        store.model_access_grants.retain(|g| g.model_id != id);
        Ok(())
    }

    async fn list_provider_instances(&self) -> Result<Vec<ProviderInstance>, DbError> {
        let store = self.store.read().unwrap();
        // Match SqlxDb's ORDER BY created_at DESC (newest first); equal
        // timestamps fall back to reverse insertion order.
        let mut indexed: Vec<(usize, ProviderInstance)> =
            store.providers.iter().cloned().enumerate().collect();
        indexed.sort_by(|a, b| {
            b.1.created_at
                .cmp(&a.1.created_at)
                .then_with(|| b.0.cmp(&a.0))
        });
        Ok(indexed.into_iter().map(|(_, p)| p).collect())
    }

    async fn get_provider_instance(&self, id: &str) -> Result<Option<ProviderInstance>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.providers.iter().find(|p| p.id == id).cloned())
    }

    async fn create_provider_instance(
        &self,
        req: CreateProviderInstanceRequest,
    ) -> Result<ProviderInstance, DbError> {
        validate_provider_kind(req.kind.as_deref())?;
        let mut store = self.store.write().unwrap();
        if store
            .providers
            .iter()
            .any(|p| p.name.to_lowercase() == req.name.to_lowercase())
        {
            return Err(DbError::UniqueViolation(format!(
                "provider name: {}",
                req.name
            )));
        }
        let now = Utc::now();
        let instance = ProviderInstance {
            id: Uuid::new_v4().to_string(),
            name: req.name,
            preset_id: req.preset_id,
            kind: req.kind.unwrap_or_else(|| "custom".to_string()),
            api_key_ref: req.api_key_ref.filter(|k| !k.trim().is_empty()),
            base_url: req.base_url.unwrap_or_default(),
            headers: req.headers,
            is_active: req.is_active,
            created_at: now,
            updated_at: now,
        };
        store.providers.push(instance.clone());
        Ok(instance)
    }

    async fn update_provider_instance(
        &self,
        id: &str,
        req: UpdateProviderInstanceRequest,
    ) -> Result<ProviderInstance, DbError> {
        validate_provider_kind(req.kind.as_deref())?;
        let mut store = self.store.write().unwrap();
        let idx = store
            .providers
            .iter()
            .position(|p| p.id == id)
            .ok_or(DbError::NotFound)?;
        if let Some(name) = &req.name {
            if store
                .providers
                .iter()
                .any(|p| p.id != id && p.name.to_lowercase() == name.to_lowercase())
            {
                return Err(DbError::UniqueViolation(format!("provider name: {}", name)));
            }
        }
        let instance = &mut store.providers[idx];
        if let Some(name) = req.name {
            instance.name = name;
        }
        if let Some(preset_id) = req.preset_id {
            // Double-option: explicit null clears the preset.
            instance.preset_id = preset_id;
        }
        if let Some(kind) = req.kind {
            instance.kind = kind;
        }
        if let Some(base_url) = req.base_url {
            instance.base_url = base_url;
        }
        if let Some(api_key_ref) = req.api_key_ref {
            instance.api_key_ref = api_key_ref.filter(|k| !k.trim().is_empty());
        }
        if let Some(headers) = req.headers {
            instance.headers = headers;
        }
        if let Some(is_active) = req.is_active {
            instance.is_active = is_active;
        }
        instance.updated_at = Utc::now();
        Ok(instance.clone())
    }

    async fn delete_provider_instance(&self, id: &str) -> Result<(), DbError> {
        let mut store = self.store.write().unwrap();
        let idx = store
            .providers
            .iter()
            .position(|p| p.id == id)
            .ok_or(DbError::NotFound)?;
        store.providers.remove(idx);
        Ok(())
    }

    async fn list_model_access_grants(
        &self,
        model_id: &str,
    ) -> Result<Vec<ModelAccessGrant>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store
            .model_access_grants
            .iter()
            .filter(|g| g.model_id == model_id)
            .cloned()
            .collect())
    }

    async fn list_all_model_access_grants(&self) -> Result<Vec<ModelAccessGrant>, DbError> {
        let store = self.store.read().unwrap();
        Ok(store.model_access_grants.clone())
    }

    async fn set_model_access_grants(
        &self,
        model_id: &str,
        grants: Vec<GrantInput>,
    ) -> Result<Vec<ModelAccessGrant>, DbError> {
        // Validate principal types
        for g in &grants {
            if g.principal_type != "team"
                && g.principal_type != "user"
                && g.principal_type != "api_key"
            {
                return Err(DbError::ValidationError(format!(
                    "invalid principal_type '{}'",
                    g.principal_type
                )));
            }
        }
        let mut store = self.store.write().unwrap();
        // Verify model exists
        if !store.gateway_models.iter().any(|m| m.id == model_id) {
            return Err(DbError::NotFound);
        }
        // Remove existing grants for this model
        store.model_access_grants.retain(|g| g.model_id != model_id);
        // Insert new grants, deduplicating by (principal_type, principal_id)
        let mut inserted: Vec<ModelAccessGrant> = Vec::new();
        for g in grants {
            if inserted.iter().any(|ig: &ModelAccessGrant| {
                ig.principal_type == g.principal_type && ig.principal_id == g.principal_id
            }) {
                continue;
            }
            let grant = ModelAccessGrant {
                id: Uuid::new_v4().to_string(),
                model_id: model_id.to_string(),
                principal_type: g.principal_type,
                principal_id: g.principal_id,
                created_at: Utc::now(),
            };
            inserted.push(grant.clone());
            store.model_access_grants.push(grant);
        }
        Ok(inserted)
    }

    async fn add_model_access_grant(
        &self,
        model_id: &str,
        principal_type: &str,
        principal_id: &str,
    ) -> Result<ModelAccessGrant, DbError> {
        if principal_type != "team" && principal_type != "user" && principal_type != "api_key" {
            return Err(DbError::ValidationError(format!(
                "invalid principal_type '{}'",
                principal_type
            )));
        }
        let mut store = self.store.write().unwrap();
        // Verify model exists
        if !store.gateway_models.iter().any(|m| m.id == model_id) {
            return Err(DbError::NotFound);
        }
        // Check for duplicate
        if let Some(existing) = store
            .model_access_grants
            .iter()
            .find(|g| {
                g.model_id == model_id
                    && g.principal_type == principal_type
                    && g.principal_id == principal_id
            })
            .cloned()
        {
            return Ok(existing);
        }
        let grant = ModelAccessGrant {
            id: Uuid::new_v4().to_string(),
            model_id: model_id.to_string(),
            principal_type: principal_type.to_string(),
            principal_id: principal_id.to_string(),
            created_at: Utc::now(),
        };
        store.model_access_grants.push(grant.clone());
        Ok(grant)
    }

    async fn remove_model_access_grant(
        &self,
        model_id: &str,
        grant_id: &str,
    ) -> Result<(), DbError> {
        let mut store = self.store.write().unwrap();
        let idx = store
            .model_access_grants
            .iter()
            .position(|g| g.id == grant_id && g.model_id == model_id)
            .ok_or(DbError::NotFound)?;
        store.model_access_grants.remove(idx);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::test;

    fn make_create_req(name: &str) -> CreateGatewayModelRequest {
        CreateGatewayModelRequest {
            name: name.to_string(),
            display_name: None,
            target_model: "gpt-4".to_string(),
            provider: "openai".to_string(),
            visibility: "public".to_string(),
            is_active: true,
            deployment_ids: vec![],
            aliases: vec![],
            description: None,
        }
    }

    #[test]
    async fn test_gateway_model_crud() {
        let db = InMemoryDb::new();

        // Create
        let req = make_create_req("my-model");
        let model = db.create_gateway_model(req).await.unwrap();
        assert_eq!(model.name, "my-model");
        assert_eq!(model.visibility, "public");
        assert!(model.is_active);

        // Get
        let got = db.get_gateway_model(&model.id).await.unwrap().unwrap();
        assert_eq!(got.name, "my-model");

        // List
        let list = db.list_gateway_models().await.unwrap();
        assert_eq!(list.len(), 1);

        // Duplicate name rejected
        let req2 = make_create_req("my-model");
        let err = db.create_gateway_model(req2).await.unwrap_err();
        assert!(matches!(err, DbError::UniqueViolation(_)));

        // Update
        let update = UpdateGatewayModelRequest {
            display_name: Some(Some("My Model".to_string())),
            ..Default::default()
        };
        let updated = db.update_gateway_model(&model.id, update).await.unwrap();
        assert_eq!(updated.display_name, Some("My Model".to_string()));

        // Delete
        db.delete_gateway_model(&model.id).await.unwrap();
        let gone = db.get_gateway_model(&model.id).await.unwrap();
        assert!(gone.is_none());
    }

    fn make_provider_req(name: &str) -> CreateProviderInstanceRequest {
        CreateProviderInstanceRequest {
            name: name.to_string(),
            preset_id: Some("nim".to_string()),
            kind: Some("custom".to_string()),
            base_url: Some("https://integrate.api.nvidia.com/v1".to_string()),
            api_key_ref: Some("env:NVIDIA_API_KEY".to_string()),
            headers: None,
            is_active: true,
        }
    }

    #[test]
    async fn test_provider_instance_crud() {
        let db = InMemoryDb::new();

        let created = db
            .create_provider_instance(make_provider_req("nim"))
            .await
            .unwrap();
        assert_eq!(created.name, "nim");
        assert_eq!(created.kind, "custom");
        assert!(created.is_active);

        let got = db
            .get_provider_instance(&created.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.base_url, "https://integrate.api.nvidia.com/v1");

        let list = db.list_provider_instances().await.unwrap();
        assert_eq!(list.len(), 1);

        // Listing order matches SqlxDb: newest first (created_at DESC).
        let second = db
            .create_provider_instance(make_provider_req("ollama"))
            .await
            .unwrap();
        let list = db.list_provider_instances().await.unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, second.id);
        assert_eq!(list[1].id, created.id);

        // Case-insensitive duplicate name is rejected.
        let err = db
            .create_provider_instance(make_provider_req("NIM"))
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::UniqueViolation(_)), "{err:?}");

        // Partial update: rename + toggle; untouched fields survive.
        let updated = db
            .update_provider_instance(
                &created.id,
                UpdateProviderInstanceRequest {
                    name: Some("nim-renamed".to_string()),
                    is_active: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.name, "nim-renamed");
        assert!(!updated.is_active);
        assert_eq!(updated.api_key_ref.as_deref(), Some("env:NVIDIA_API_KEY"));

        // Explicit null clears the stored reference.
        let cleared = db
            .update_provider_instance(
                &created.id,
                UpdateProviderInstanceRequest {
                    api_key_ref: Some(None),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(cleared.api_key_ref, None);

        // Explicit null clears the preset (double-option semantics).
        let preset_cleared = db
            .update_provider_instance(
                &created.id,
                UpdateProviderInstanceRequest {
                    preset_id: Some(None),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(preset_cleared.preset_id, None);

        db.delete_provider_instance(&created.id).await.unwrap();
        assert!(db
            .get_provider_instance(&created.id)
            .await
            .unwrap()
            .is_none());
        assert!(matches!(
            db.delete_provider_instance(&created.id).await.unwrap_err(),
            DbError::NotFound
        ));
    }

    #[test]
    async fn test_find_by_name_or_alias() {
        let db = InMemoryDb::new();

        let req = CreateGatewayModelRequest {
            name: "primary".to_string(),
            display_name: None,
            target_model: "gpt-4".to_string(),
            provider: "openai".to_string(),
            visibility: "public".to_string(),
            is_active: true,
            deployment_ids: vec![],
            aliases: vec!["alias1".to_string(), "alias2".to_string()],
            description: None,
        };
        let model = db.create_gateway_model(req).await.unwrap();

        // Find by name
        let by_name = db
            .find_gateway_model_by_name_or_alias("primary")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by_name.id, model.id);

        // Find by alias
        let by_alias = db
            .find_gateway_model_by_name_or_alias("alias1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by_alias.id, model.id);

        // Not found
        let not_found = db
            .find_gateway_model_by_name_or_alias("nonexistent")
            .await
            .unwrap();
        assert!(not_found.is_none());
    }

    #[test]
    async fn test_access_grants() {
        let db = InMemoryDb::new();

        let req = make_create_req("restricted-model");
        let model = db.create_gateway_model(req).await.unwrap();

        // Add grant
        let grant = db
            .add_model_access_grant(&model.id, "team", "team-123")
            .await
            .unwrap();
        assert_eq!(grant.principal_type, "team");
        assert_eq!(grant.principal_id, "team-123");

        // Duplicate add returns existing
        let grant2 = db
            .add_model_access_grant(&model.id, "team", "team-123")
            .await
            .unwrap();
        assert_eq!(grant.id, grant2.id);

        // List grants for model
        let grants = db.list_model_access_grants(&model.id).await.unwrap();
        assert_eq!(grants.len(), 1);

        // Set grants (replaces)
        let new_grants = vec![
            GrantInput {
                principal_type: "user".to_string(),
                principal_id: "user-456".to_string(),
            },
            GrantInput {
                principal_type: "user".to_string(),
                principal_id: "user-456".to_string(),
            },
        ];
        let set = db
            .set_model_access_grants(&model.id, new_grants)
            .await
            .unwrap();
        assert_eq!(set.len(), 1); // Deduplicated

        let listed = db.list_model_access_grants(&model.id).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].principal_type, "user");

        // List all grants
        let all = db.list_all_model_access_grants().await.unwrap();
        assert_eq!(all.len(), 1);

        // Remove grant
        db.remove_model_access_grant(&model.id, &set[0].id)
            .await
            .unwrap();
        let after_remove = db.list_model_access_grants(&model.id).await.unwrap();
        assert_eq!(after_remove.len(), 0);
    }

    #[test]
    async fn test_cascade_delete_grants() {
        let db = InMemoryDb::new();

        let req = make_create_req("cascade-model");
        let model = db.create_gateway_model(req).await.unwrap();

        db.add_model_access_grant(&model.id, "team", "team-789")
            .await
            .unwrap();

        let all_before = db.list_all_model_access_grants().await.unwrap();
        assert_eq!(all_before.len(), 1);

        db.delete_gateway_model(&model.id).await.unwrap();

        let all_after = db.list_all_model_access_grants().await.unwrap();
        assert_eq!(all_after.len(), 0);
    }

    #[test]
    async fn test_invalid_principal_type() {
        let db = InMemoryDb::new();

        let req = make_create_req("test-model");
        let model = db.create_gateway_model(req).await.unwrap();

        let err = db
            .add_model_access_grant(&model.id, "invalid_type", "id-123")
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::ValidationError(_)));
    }

    #[test]
    async fn test_invalid_visibility() {
        let db = InMemoryDb::new();

        let req = CreateGatewayModelRequest {
            name: "bad-vis".to_string(),
            display_name: None,
            target_model: "gpt-4".to_string(),
            provider: "openai".to_string(),
            visibility: "invalid".to_string(),
            is_active: true,
            deployment_ids: vec![],
            aliases: vec![],
            description: None,
        };
        let err = db.create_gateway_model(req).await.unwrap_err();
        assert!(matches!(err, DbError::ValidationError(_)));
    }
}
