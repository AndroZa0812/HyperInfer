use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tracing::debug;

use crate::config::{mask_secret, validate_endpoint_url};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GatewayModelEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_per_1m: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RolePreset {
    pub id: String,
    pub name: String,
    pub description: String,
    pub architect_model: String,
    pub editor_model: String,
    pub compaction_model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GatewayStatus {
    pub connected: bool,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masked_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub pii_redaction_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_remaining_cents: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_limit_cents: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_cents: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpm_remaining: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpm_remaining: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_dashboard_url: Option<String>,
    pub models: Vec<GatewayModelEntry>,
    pub presets: Vec<RolePreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Secret-free summary of one provider instance configured on the gateway
/// (the server's `GET /v1/providers` view — no base_url, no hints, no keys).
#[derive(Debug, Clone, PartialEq)]
pub struct GatewayProviderSummary {
    pub name: String,
    pub preset_id: Option<String>,
    pub kind: String,
    pub is_active: bool,
    pub api_key_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TrajectorySyncEvent {
    pub timestamp: DateTime<Utc>,
    pub kind: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TrajectorySyncPayload {
    pub session_key: String,
    #[serde(default = "default_agent_name")]
    pub agent_name: String,
    pub model: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
    pub cost_cents: f64,
    pub cache_savings_cents: f64,
    pub trajectory: Vec<TrajectorySyncEvent>,
}

fn default_agent_name() -> String {
    "hypercode".to_string()
}

pub fn default_role_presets(models: &[GatewayModelEntry]) -> Vec<RolePreset> {
    if models.is_empty() {
        return vec![
            RolePreset {
                id: "balanced".to_string(),
                name: "Balanced".to_string(),
                description: "Good mix of quality and speed".to_string(),
                architect_model: "gpt-4o".to_string(),
                editor_model: "gpt-4o-mini".to_string(),
                compaction_model: "gpt-4o-mini".to_string(),
            },
            RolePreset {
                id: "max-quality".to_string(),
                name: "Max Quality".to_string(),
                description: "Best models for all roles".to_string(),
                architect_model: "gpt-4o".to_string(),
                editor_model: "gpt-4o".to_string(),
                compaction_model: "gpt-4o".to_string(),
            },
            RolePreset {
                id: "budget-local".to_string(),
                name: "Budget / Local".to_string(),
                description: "Cheapest or local models".to_string(),
                architect_model: "gpt-4o-mini".to_string(),
                editor_model: "ollama/llama3".to_string(),
                compaction_model: "ollama/llama3".to_string(),
            },
        ];
    }

    let best = models
        .iter()
        .find(|m| {
            let id = m.id.to_lowercase();
            id.contains("gpt-4")
                || id.contains("claude-3")
                || id.contains("claude-4")
                || id.contains("opus")
                || id.contains("sonnet")
        })
        .map(|m| m.id.clone())
        .unwrap_or_else(|| models[0].id.clone());

    let mid = models
        .iter()
        .find(|m| {
            let id = m.id.to_lowercase();
            id.contains("gpt-3.5")
                || id.contains("gpt-4o-mini")
                || id.contains("claude-3-haiku")
                || id.contains("haiku")
                || id.contains("flash")
                || id.contains("mini")
        })
        .map(|m| m.id.clone())
        .unwrap_or_else(|| {
            models
                .get(1)
                .map(|m| m.id.clone())
                .unwrap_or_else(|| models[0].id.clone())
        });

    let local = models
        .iter()
        .find(|m| {
            let id = m.id.to_lowercase();
            id.contains("local")
                || id.contains("ollama")
                || id.contains("llama")
                || id.contains("qwen")
        })
        .map(|m| m.id.clone())
        .unwrap_or_else(|| {
            models
                .last()
                .map(|m| m.id.clone())
                .unwrap_or_else(|| models[0].id.clone())
        });

    vec![
        RolePreset {
            id: "balanced".to_string(),
            name: "Balanced".to_string(),
            description: "Good mix of quality and speed".to_string(),
            architect_model: best.clone(),
            editor_model: mid.clone(),
            compaction_model: mid.clone(),
        },
        RolePreset {
            id: "max-quality".to_string(),
            name: "Max Quality".to_string(),
            description: "Best models for all roles".to_string(),
            architect_model: best.clone(),
            editor_model: best.clone(),
            compaction_model: best,
        },
        RolePreset {
            id: "budget-local".to_string(),
            name: "Budget / Local".to_string(),
            description: "Cheapest or local models".to_string(),
            architect_model: mid,
            editor_model: local.clone(),
            compaction_model: local,
        },
    ]
}

fn get_redaction_regexes() -> &'static [Regex] {
    static REGEXES: OnceLock<Vec<Regex>> = OnceLock::new();
    REGEXES.get_or_init(|| {
        vec![
            Regex::new(r"sk[-_][A-Za-z0-9_-]{6,}").unwrap(),
            Regex::new(r"vk_[A-Za-z0-9_-]{6,}").unwrap(),
            Regex::new(r"ghp_[A-Za-z0-9]{10,}").unwrap(),
            Regex::new(r"AIza[A-Za-z0-9_-]{10,}").unwrap(),
            Regex::new(r"(?i)Bearer\s+[A-Za-z0-9._-]{8,}").unwrap(),
        ]
    })
}

pub fn redact_sensitive_text(input: &str, extra_secrets: &[&str]) -> String {
    let mut result = hyperinfer_core::RedactionPlugin::with_defaults().redact_str(input);

    for secret in extra_secrets {
        if !secret.is_empty() {
            result = result.replace(secret, "[REDACTED_SECRET]");
        }
    }

    for regex in get_redaction_regexes() {
        result = regex.replace_all(&result, "[REDACTED_SECRET]").to_string();
    }

    result
}

pub fn redact_trajectory_payload(payload: &mut TrajectorySyncPayload, extra_secrets: &[&str]) {
    payload.agent_name = redact_sensitive_text(&payload.agent_name, extra_secrets);
    if let Some(title) = &mut payload.title {
        *title = redact_sensitive_text(title, extra_secrets);
    }
    for event in &mut payload.trajectory {
        event.content = redact_sensitive_text(&event.content, extra_secrets);
        if let Some(tool_name) = &mut event.tool_name {
            *tool_name = redact_sensitive_text(tool_name, extra_secrets);
        }
        if let Some(mcp_server) = &mut event.mcp_server {
            *mcp_server = redact_sensitive_text(mcp_server, extra_secrets);
        }
    }
}

pub struct GatewayClient {
    base_url: String,
    api_key: Option<String>,
    http: reqwest::Client,
}

impl GatewayClient {
    pub fn new(base_url: &str, api_key: Option<String>) -> Result<Self, String> {
        let validated = validate_endpoint_url(base_url)?;
        let base_url = validated.trim_end_matches('/').to_string();
        let api_key = api_key.filter(|k| !k.trim().is_empty());
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {}", e))?;
        Ok(Self {
            base_url,
            api_key,
            http,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn masked_key(&self) -> Option<String> {
        self.api_key.as_ref().map(|k| mask_secret(k))
    }

    pub fn fleet_dashboard_url(&self) -> String {
        format!("{}/agent-sessions", self.base_url)
    }

    pub async fn probe(&self) -> GatewayStatus {
        let auth_header = self.api_key.as_ref().map(|k| format!("Bearer {}", k));

        // Probe auth config
        let mut req = self.http.get(format!("{}/v1/auth/config", self.base_url));
        if let Some(auth) = &auth_header {
            req = req.header("Authorization", auth);
        }
        let auth_resp = req.send().await;

        let (connected, mode, fleet_url, pii_redaction_active) = match auth_resp {
            Ok(resp) if resp.status().is_success() => {
                let body = resp.json::<serde_json::Value>().await.ok();
                let mode = body.as_ref().and_then(|v| {
                    v.get("mode")
                        .and_then(|m| m.as_str())
                        .map(|s| s.to_string())
                });
                let fleet = body
                    .as_ref()
                    .and_then(|v| v.get("fleet_dashboard_url").and_then(|m| m.as_str()))
                    .and_then(|s| validate_endpoint_url(s).ok());
                let pii = body
                    .as_ref()
                    .and_then(|v| {
                        v.get("pii_redaction_active")
                            .or_else(|| v.get("pii_redaction_enabled"))
                            .or_else(|| v.get("redaction_enabled"))
                            .and_then(|val| val.as_bool())
                    })
                    .unwrap_or(false);
                (true, mode, fleet, pii)
            }
            Ok(resp) => {
                let status = resp.status();
                (
                    false,
                    Some(format!("auth/config returned HTTP {}", status)),
                    None,
                    false,
                )
            }
            Err(e) => (
                false,
                Some(format!("auth/config request failed: {}", e)),
                None,
                false,
            ),
        };

        if !connected {
            return GatewayStatus {
                connected: false,
                configured: true,
                gateway_url: Some(self.base_url.clone()),
                masked_key: self.masked_key(),
                mode: None,
                pii_redaction_active,
                budget_remaining_cents: None,
                budget_limit_cents: None,
                total_cost_cents: None,
                rpm_remaining: None,
                tpm_remaining: None,
                fleet_dashboard_url: fleet_url,
                models: Vec::new(),
                presets: default_role_presets(&[]),
                error: mode,
            };
        }

        // Best-effort models
        let mut models_req = self.http.get(format!("{}/v1/models", self.base_url));
        if let Some(auth) = &auth_header {
            models_req = models_req.header("Authorization", auth);
        }
        let models = match models_req.send().await {
            Ok(resp) if resp.status().is_success() => resp
                .json::<serde_json::Value>()
                .await
                .ok()
                .map(|v| parse_models_response(&v))
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        // Best-effort usage summary
        let mut usage_req = self.http.get(format!("{}/v1/usage/summary", self.base_url));
        if let Some(auth) = &auth_header {
            usage_req = usage_req.header("Authorization", auth);
        }
        let (
            rpm_remaining,
            tpm_remaining,
            total_cost_cents,
            budget_remaining_cents,
            budget_limit_cents,
        ) = match usage_req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let rpm = resp
                    .headers()
                    .get("x-ratelimit-remaining-requests")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let tpm = resp
                    .headers()
                    .get("x-ratelimit-remaining-tokens")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let body = resp.json::<serde_json::Value>().await.ok();
                let total_cost = body
                    .as_ref()
                    .and_then(|v| v.get("total_cost_cents"))
                    .and_then(|v| v.as_f64());
                let budget_remaining = body
                    .as_ref()
                    .and_then(|v| v.get("budget_remaining_cents"))
                    .and_then(|v| v.as_i64());
                let budget_limit = body
                    .as_ref()
                    .and_then(|v| v.get("budget_limit_cents"))
                    .and_then(|v| v.as_i64());
                (rpm, tpm, total_cost, budget_remaining, budget_limit)
            }
            _ => (None, None, None, None, None),
        };

        GatewayStatus {
            connected: true,
            configured: true,
            gateway_url: Some(self.base_url.clone()),
            masked_key: self.masked_key(),
            mode,
            pii_redaction_active,
            budget_remaining_cents,
            budget_limit_cents,
            total_cost_cents,
            rpm_remaining,
            tpm_remaining,
            fleet_dashboard_url: fleet_url.or(Some(self.fleet_dashboard_url())),
            models: models.clone(),
            presets: default_role_presets(&models),
            error: None,
        }
    }

    /// Fetch the gateway's secret-free provider visibility list
    /// (`GET /v1/providers`). Best-effort configuration sync: inference
    /// itself still flows through the gateway proxy/models.
    pub async fn fetch_providers(&self) -> Result<Vec<GatewayProviderSummary>, String> {
        let mut req = self.http.get(format!("{}/v1/providers", self.base_url));
        if let Some(key) = &self.api_key {
            req = req.header("Authorization", format!("Bearer {key}"));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("providers request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("providers returned HTTP {}", resp.status()));
        }
        let value: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("failed to parse providers response: {e}"))?;
        Ok(parse_gateway_providers(&value))
    }

    pub async fn sync_trajectory(&self, payload: &TrajectorySyncPayload) -> Result<(), String> {
        let mut redacted = payload.clone();
        let extra_secrets: Vec<&str> = self
            .api_key
            .as_ref()
            .map(|k| vec![k.as_str()])
            .unwrap_or_default();
        redact_trajectory_payload(&mut redacted, &extra_secrets);

        let auth_header = self.api_key.as_ref().map(|k| format!("Bearer {}", k));

        let mut req = self
            .http
            .post(format!("{}/v1/agent/sessions", self.base_url))
            .json(&redacted);
        if let Some(auth) = auth_header {
            req = req.header("Authorization", auth);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("trajectory sync request failed: {}", e))?;

        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("trajectory sync returned HTTP {}", resp.status()))
        }
    }

    pub fn spawn_trajectory_sync(self: Arc<Self>, payload: TrajectorySyncPayload) {
        tokio::spawn(async move {
            if let Err(e) = self.sync_trajectory(&payload).await {
                debug!("trajectory sync failed: {}", e);
            }
        });
    }
}

/// Parse a `GET /v1/providers` response tolerantly: bare array or
/// `{"providers": [...]}` wrapper; missing fields fall back to defaults.
fn parse_gateway_providers(json: &serde_json::Value) -> Vec<GatewayProviderSummary> {
    let list = json
        .as_array()
        .or_else(|| json.get("providers").and_then(|v| v.as_array()));
    match list {
        Some(arr) => arr
            .iter()
            .filter_map(|item| {
                let name = item.get("name")?.as_str()?.to_string();
                Some(GatewayProviderSummary {
                    name,
                    preset_id: item
                        .get("preset_id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    kind: item
                        .get("kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("custom")
                        .to_string(),
                    is_active: item
                        .get("is_active")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true),
                    api_key_configured: item
                        .get("api_key_configured")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                })
            })
            .collect(),
        None => Vec::new(),
    }
}

fn parse_models_response(json: &serde_json::Value) -> Vec<GatewayModelEntry> {
    let list = json
        .get("data")
        .or_else(|| json.get("models"))
        .and_then(|v| v.as_array());

    match list {
        Some(arr) => arr
            .iter()
            .filter_map(|item| {
                let id = item.get("id")?.as_str()?.to_string();
                let provider = item
                    .get("provider")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let context_window = item.get("context_window").and_then(|v| v.as_u64());
                let input_cost = item.get("input_cost_per_1m").and_then(|v| v.as_f64());
                let output_cost = item.get("output_cost_per_1m").and_then(|v| v.as_f64());
                Some(GatewayModelEntry {
                    id,
                    provider,
                    context_window,
                    input_cost_per_1m: input_cost,
                    output_cost_per_1m: output_cost,
                })
            })
            .collect(),
        None => Vec::new(),
    }
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod tests;
