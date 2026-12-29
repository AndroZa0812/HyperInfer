//! Persistent configuration and credential management for HyperCode.

use crate::agent::ApprovalMode;
use hyperinfer_client::HyperInferClient;
use hyperinfer_core::types::{Config, Provider};
use hyperinfer_providers::openai::OpenAiProvider;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use url::Url;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

/// Resolve the HyperCode configuration directory.
///
/// Priority: `HYPERCODE_CONFIG_DIR` > `$XDG_CONFIG_HOME/hypercode` > `$HOME/.config/hypercode`.
pub fn config_dir() -> Result<PathBuf, String> {
    if let Some(dir) = env::var("HYPERCODE_CONFIG_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        return Ok(PathBuf::from(dir));
    }
    if let Some(xdg) = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        return Ok(PathBuf::from(xdg).join("hypercode"));
    }
    if let Some(home) = env::var("HOME").ok().filter(|s| !s.trim().is_empty()) {
        return Ok(PathBuf::from(home).join(".config").join("hypercode"));
    }
    Err("Could not determine config directory: HOME not set".to_string())
}

/// Subagent configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SubagentConfig {
    /// Maximum number of concurrent subagents (clamped to >= 1).
    pub max_concurrent: usize,
    /// Default step budget for explore subagents.
    pub explore_max_steps: usize,
    /// Default step budget for worker subagents.
    pub worker_max_steps: usize,
    /// Timeout for explore subagents in seconds.
    pub explore_timeout_secs: u64,
    /// Timeout for worker subagents in seconds.
    pub worker_timeout_secs: u64,
    /// Optional model override for all subagents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Optional model override for explore subagents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explore_model: Option<String>,
    /// Optional model override for worker subagents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_model: Option<String>,
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 4,
            explore_max_steps: 15,
            worker_max_steps: 25,
            explore_timeout_secs: 120,
            worker_timeout_secs: 300,
            default_model: None,
            explore_model: None,
            worker_model: None,
        }
    }
}

impl SubagentConfig {
    /// Clamp values into their documented ranges: concurrency and timeouts at
    /// least 1, step budgets 1..=40.
    pub fn clamped(mut self) -> Self {
        self.max_concurrent = self.max_concurrent.max(1);
        self.explore_max_steps = self.explore_max_steps.clamp(1, 40);
        self.worker_max_steps = self.worker_max_steps.clamp(1, 40);
        self.explore_timeout_secs = self.explore_timeout_secs.max(1);
        self.worker_timeout_secs = self.worker_timeout_secs.max(1);
        self
    }
}

/// Memory subsystem settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MemorySettings {
    pub enabled: bool,
    pub write_approval: bool,
    pub tier0_token_cap: usize,
    pub remote_enabled: bool,
    pub repo_id: Option<String>,
    pub remote_scopes: String,
    pub embedding_model: Option<String>,
    pub embedding_dimensions: Option<u32>,
    pub embedding_max_tokens: Option<u32>,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            write_approval: true,
            tier0_token_cap: 800,
            remote_enabled: true,
            repo_id: None,
            remote_scopes: "repo,team".to_string(),
            embedding_model: None,
            embedding_dimensions: None,
            embedding_max_tokens: None,
        }
    }
}

/// User-facing settings (non-secret).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct HyperCodeSettings {
    pub default_model: String,
    pub editor_model: Option<String>,
    pub compaction_model: Option<String>,
    pub approval_mode: String,
    /// Legacy single-URL slots — read for migration, written back only
    /// while still populated (the endpoint store supersedes them).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub local_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub gateway_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_base_url: Option<String>,
    /// Named OpenAI-compatible endpoints — the provider-based store that
    /// supersedes the single-URL legacy slots above (kept only so old
    /// files load and can migrate losslessly).
    #[serde(default)]
    pub endpoints: Vec<EndpointConfig>,
    /// The endpoint bare model ids route to (`providers use <name>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_endpoint: Option<String>,
    /// Subagent configuration.
    #[serde(default)]
    pub subagents: SubagentConfig,
    /// Memory subsystem configuration.
    #[serde(default)]
    pub memory: MemorySettings,
    /// Context compaction configuration.
    #[serde(default)]
    pub compaction: crate::context::CompactionConfig,
    /// Default reasoning effort level for models that support it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<hyperinfer_core::ReasoningEffort>,
}

/// API keys and secrets.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct HyperCodeCredentials {
    pub openai_api_key: Option<String>,
    pub anthropic_api_key: Option<String>,
    pub gemini_api_key: Option<String>,
    pub antigravity_api_key: Option<String>,
    pub local_api_key: Option<String>,
    pub gateway_api_key: Option<String>,
    pub custom_api_key: Option<String>,
}

/// Top-level persisted configuration.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PersistedConfig {
    pub settings: HyperCodeSettings,
    pub credentials: HyperCodeCredentials,
}

/// One named OpenAI-compatible endpoint (a provider record). The unit of
/// `hypercode providers add` — upserted by name, never silently replaced.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct EndpointConfig {
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Coarse category: `local` | `gateway` | `custom`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Extra request headers (e.g. an `x-opencode-session` for OpenCode Go).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<std::collections::HashMap<String, String>>,
}

/// Endpoint names that would hijack a built-in cloud provider's
/// `api_keys`/registry slot — forbidden.
pub const RESERVED_ENDPOINT_NAMES: &[&str] =
    &["openai", "anthropic", "gemini", "antigravity", "other"];

/// Validate an endpoint name: non-blank, slash-free, whitespace-free, and
/// not a reserved built-in provider name (case-insensitive).
pub fn validate_endpoint_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("endpoint name must not be empty".to_string());
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(format!(
            "endpoint name must not contain '/' or '\\\\': {name:?}"
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(format!(
            "endpoint name must not contain whitespace: {name:?}"
        ));
    }
    let lowered = trimmed.to_ascii_lowercase();
    if RESERVED_ENDPOINT_NAMES.contains(&lowered.as_str()) {
        return Err(format!(
            "'{trimmed}' is reserved for a built-in provider; pick another name"
        ));
    }
    Ok(())
}

/// Upsert an endpoint by name with **field-merge** semantics: an existing
/// entry keeps any field the incoming record leaves unset (`api_key`,
/// `kind`, `headers`), so a re-add can never silently drop a stored key.
/// `base_url` is required on every record (it is always known: preset
/// default or `--url`). New names are validated first. Insertion order is
/// preserved.
pub fn upsert_endpoint(cfg: &mut PersistedConfig, incoming: EndpointConfig) -> Result<(), String> {
    let name = incoming.name.trim().to_string();
    if name.is_empty() {
        return Err("endpoint name must not be empty".to_string());
    }
    let lowered = name.to_ascii_lowercase();
    if let Some(existing) = cfg
        .settings
        .endpoints
        .iter_mut()
        .find(|e| e.name.to_ascii_lowercase() == lowered)
    {
        existing.base_url = incoming.base_url;
        if incoming.api_key.is_some() {
            existing.api_key = incoming.api_key;
        }
        if incoming.kind.is_some() {
            existing.kind = incoming.kind;
        }
        if incoming.headers.is_some() {
            existing.headers = incoming.headers;
        }
        return Ok(());
    }
    validate_endpoint_name(&name)?;
    let mut record = incoming;
    record.name = name;
    cfg.settings.endpoints.push(record);
    Ok(())
}

/// Remove an endpoint by name (case-insensitive). Returns whether it
/// existed. If it was the configured default, the default is cleared so a
/// stale setting can never point at a removed provider.
pub fn remove_endpoint(cfg: &mut PersistedConfig, name: &str) -> Result<bool, String> {
    let lowered = name.trim().to_ascii_lowercase();
    let before = cfg.settings.endpoints.len();
    cfg.settings
        .endpoints
        .retain(|e| e.name.to_ascii_lowercase() != lowered);
    let removed = cfg.settings.endpoints.len() < before;
    if removed {
        let is_default = cfg
            .settings
            .default_endpoint
            .as_deref()
            .map(|d| d.trim().to_ascii_lowercase())
            .is_some_and(|d| d == lowered);
        if is_default {
            cfg.settings.default_endpoint = None;
        }
    }
    Ok(removed)
}

/// Status of a single provider's secret configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderSecretStatus {
    pub configured: bool,
    pub source: String,
    pub masked_key: Option<String>,
}

/// Redacted view of all provider secrets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RedactedProviders {
    pub openai: ProviderSecretStatus,
    pub anthropic: ProviderSecretStatus,
    pub gemini: ProviderSecretStatus,
    pub antigravity: ProviderSecretStatus,
    pub local: ProviderSecretStatus,
    pub gateway: ProviderSecretStatus,
    pub custom: ProviderSecretStatus,
}

/// Status of one named endpoint (safe for display).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EndpointStatus {
    pub name: String,
    pub base_url: String,
    pub kind: String,
    pub api_key_configured: bool,
    pub masked_key: Option<String>,
}

/// Redacted view of the full configuration (safe for display).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RedactedConfigView {
    pub default_model: String,
    pub editor_model: Option<String>,
    pub compaction_model: Option<String>,
    pub approval_mode: String,
    pub local_url: String,
    pub gateway_url: String,
    pub custom_base_url: Option<String>,
    /// Named endpoints — the provider-based store (masked keys only).
    pub endpoints: Vec<EndpointStatus>,
    /// The endpoint bare ids route to (`providers use <name>`), if set.
    #[serde(default)]
    pub default_endpoint: Option<String>,
    /// Resolved reasoning effort level (`HYPERCODE_EFFORT` > persisted).
    #[serde(default)]
    pub effort: Option<hyperinfer_core::ReasoningEffort>,
    pub providers: RedactedProviders,
}

/// Normalize an endpoint URL by trimming whitespace, trailing slashes, and optional `/v1` suffix.
///
/// `http://127.0.0.1:9931`, `http://127.0.0.1:9931/`, `http://127.0.0.1:9931/v1`, and
/// `http://127.0.0.1:9931/v1/` all normalize to `http://127.0.0.1:9931`.
pub fn normalize_endpoint_url(raw: &str) -> String {
    let mut url = raw.trim().to_string();
    // Trim trailing slashes
    while url.ends_with('/') {
        url.pop();
    }
    // Strip trailing /v1 (case-insensitive)
    if url.to_lowercase().ends_with("/v1") {
        url = url[..url.len() - 3].to_string();
    }
    url
}

/// Validate an endpoint URL string.
pub fn validate_endpoint_url(raw: &str) -> Result<String, String> {
    let url = Url::parse(raw).map_err(|e| format!("Invalid URL: {}", e))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(format!(
            "URL scheme must be http or https, got: {}",
            url.scheme()
        ));
    }
    if url.host_str().is_none() || url.host_str().unwrap().is_empty() {
        return Err("URL must have a non-empty host".to_string());
    }
    if url.username() != "" || url.password().is_some() {
        return Err("URL must not contain username or password".to_string());
    }
    Ok(normalize_endpoint_url(url.as_ref()))
}

/// Validate an approval mode string.
pub fn validate_approval_mode(raw: &str) -> Result<ApprovalMode, String> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "auto" => Ok(ApprovalMode::AutoApprove),
        "smart" => Ok(ApprovalMode::SmartSandbox),
        "mutations" => Ok(ApprovalMode::ApproveMutations),
        "all" => Ok(ApprovalMode::ApproveAll),
        "chat" => Ok(ApprovalMode::ChatOnly),
        "plan" => Ok(ApprovalMode::Plan),
        _ => Err(format!(
            "Invalid approval mode '{}'. Valid values: auto, smart, mutations, all, chat, plan",
            raw
        )),
    }
}

/// Convert an ApprovalMode to its string representation.
pub fn approval_mode_to_str(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::AutoApprove => "auto",
        ApprovalMode::SmartSandbox => "smart",
        ApprovalMode::ApproveMutations => "mutations",
        ApprovalMode::ApproveAll => "all",
        ApprovalMode::ChatOnly => "chat",
        ApprovalMode::Plan => "plan",
    }
}

/// Mask a secret for display (show first 4 and last 4 characters).
pub fn mask_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() < 12 {
        return "****".to_string();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{}...{}", prefix, suffix)
}

/// Migrate the legacy single-URL slots (`local_url` / `gateway_url` /
/// `custom_base_url` and their paired credential keys) into named
/// endpoints — the lossless, idempotent step of the provider-based
/// migration. Returns one human-readable notice per consumed slot.
///
/// A pre-existing endpoint of the same name always wins over stale legacy
/// values (the legacy credential is merged in only if the record has no
/// key), and the legacy fields are cleared either way so there is exactly
/// one source of truth afterward. Crash-safety is by construction in
/// `ConfigStore::save`: settings — now carrying any moved keys — are
/// written before credentials, so an interrupted save can leave a key in
/// both files but never in neither.
pub fn migrate_legacy_slots(
    settings: &mut HyperCodeSettings,
    credentials: &mut HyperCodeCredentials,
) -> Vec<String> {
    let mut notices = Vec::new();

    // --- local -----------------------------------------------------------
    if !settings.local_url.trim().is_empty() {
        let key = credentials.local_api_key.take();
        if let Some(ep) = settings
            .endpoints
            .iter_mut()
            .find(|e| e.name.eq_ignore_ascii_case("local"))
        {
            if ep.api_key.is_none() {
                ep.api_key = key.clone();
            }
            notices.push("Legacy local_url consumed; existing endpoint 'local' kept".to_string());
        } else {
            settings.endpoints.push(EndpointConfig {
                name: "local".to_string(),
                base_url: settings.local_url.trim().to_string(),
                api_key: key.clone(),
                kind: Some("local".to_string()),
                headers: None,
            });
            notices.push(format!(
                "Migrated local_url → [[endpoints]] entry 'local'{}",
                if key.is_some() {
                    " (with its API key)"
                } else {
                    ""
                }
            ));
        }
        settings.local_url = String::new();
    }

    // --- gateway ---------------------------------------------------------
    if !settings.gateway_url.trim().is_empty() {
        let key = credentials.gateway_api_key.take();
        if let Some(ep) = settings
            .endpoints
            .iter_mut()
            .find(|e| e.name.eq_ignore_ascii_case("gateway"))
        {
            if ep.api_key.is_none() {
                ep.api_key = key.clone();
            }
            notices
                .push("Legacy gateway_url consumed; existing endpoint 'gateway' kept".to_string());
        } else {
            settings.endpoints.push(EndpointConfig {
                name: "gateway".to_string(),
                base_url: settings.gateway_url.trim().to_string(),
                api_key: key.clone(),
                kind: Some("gateway".to_string()),
                headers: None,
            });
            notices.push(format!(
                "Migrated gateway_url → [[endpoints]] entry 'gateway'{}",
                if key.is_some() {
                    " (with its API key)"
                } else {
                    ""
                }
            ));
        }
        settings.gateway_url = String::new();
    }

    // --- custom ----------------------------------------------------------
    if let Some(custom_url) = settings.custom_base_url.take() {
        if !custom_url.trim().is_empty() {
            let key = credentials.custom_api_key.take();
            if let Some(ep) = settings
                .endpoints
                .iter_mut()
                .find(|e| e.name.eq_ignore_ascii_case("custom"))
            {
                if ep.api_key.is_none() {
                    ep.api_key = key.clone();
                }
                notices.push(
                    "Legacy custom_base_url consumed; existing endpoint 'custom' kept".to_string(),
                );
            } else {
                settings.endpoints.push(EndpointConfig {
                    name: "custom".to_string(),
                    base_url: custom_url.trim().to_string(),
                    api_key: key.clone(),
                    kind: Some("custom".to_string()),
                    headers: None,
                });
                notices.push(format!(
                    "Migrated custom_base_url → [[endpoints]] entry 'custom'{}",
                    if key.is_some() {
                        " (with its API key)"
                    } else {
                        ""
                    }
                ));
            }
        }
    }

    notices
}

/// Upsert a legacy slot's URL onto its named endpoint record.
fn upsert_slot_url(cfg: &mut PersistedConfig, name: &str, url: String, kind: &str) {
    // "local"/"gateway"/"custom" are never reserved names, so upsert
    // cannot fail; existing key/kind/headers survive via field-merge.
    let _ = upsert_endpoint(
        cfg,
        EndpointConfig {
            name: name.to_string(),
            base_url: url,
            api_key: None,
            kind: Some(kind.to_string()),
            headers: None,
        },
    );
}

/// Attach an API key to a legacy slot's endpoint (field-level: the URL and
/// other fields survive). Errors if the endpoint does not exist yet.
fn upsert_slot_key(cfg: &mut PersistedConfig, name: &str, key: &str) -> Result<(), String> {
    let existing_url = cfg
        .settings
        .endpoints
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))
        .map(|e| e.base_url.clone());
    let Some(base_url) = existing_url else {
        return Err(format!(
            "No '{}' endpoint to attach the key to — set {}_url first",
            name, name
        ));
    };
    upsert_endpoint(
        cfg,
        EndpointConfig {
            name: name.to_string(),
            base_url,
            api_key: Some(key.to_string()),
            kind: None,
            headers: None,
        },
    )
}

/// Clear an endpoint's api_key field (no error when absent — matches the
/// legacy no-op unset semantics).
fn clear_slot_key(cfg: &mut PersistedConfig, name: &str) {
    if let Some(ep) = cfg
        .settings
        .endpoints
        .iter_mut()
        .find(|e| e.name.eq_ignore_ascii_case(name))
    {
        ep.api_key = None;
    }
}

/// Persistent configuration store.
pub struct ConfigStore {
    dir: PathBuf,
}

impl ConfigStore {
    /// Create a ConfigStore at the default location.
    pub fn default_location() -> Result<Self, String> {
        let dir = config_dir()?;
        Ok(Self { dir })
    }

    /// Create a ConfigStore at a specific directory.
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Get the configuration directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path to the settings file.
    pub fn config_path(&self) -> PathBuf {
        self.dir.join("config.toml")
    }

    /// Path to the credentials file.
    pub fn credentials_path(&self) -> PathBuf {
        self.dir.join("credentials.toml")
    }

    /// Load persisted configuration (returns defaults if files are missing).
    ///
    /// Runs the legacy-slot migration; when it consumed anything, the
    /// migrated form is persisted back immediately (settings — carrying any
    /// moved keys — are written before credentials) and a one-line notice
    /// per slot is printed.
    pub fn load(&self) -> Result<PersistedConfig, String> {
        let mut settings = self.load_settings();
        let mut credentials = self.load_credentials();
        let notices = migrate_legacy_slots(&mut settings, &mut credentials);
        let cfg = PersistedConfig {
            settings,
            credentials,
        };
        if !notices.is_empty() {
            self.save(&cfg)?;
            for notice in notices {
                eprintln!("hypercode: {notice}");
            }
        }
        Ok(cfg)
    }

    pub fn load_settings(&self) -> HyperCodeSettings {
        let path = self.config_path();
        if !path.exists() {
            return HyperCodeSettings::default();
        }
        match fs::read_to_string(&path) {
            Ok(contents) => match toml::from_str(&contents) {
                Ok(cfg) => cfg,
                Err(e) => {
                    eprintln!("Warning: failed to parse {}: {}", path.display(), e);
                    HyperCodeSettings::default()
                }
            },
            Err(e) => {
                eprintln!("Warning: failed to read {}: {}", path.display(), e);
                HyperCodeSettings::default()
            }
        }
    }

    pub fn load_credentials(&self) -> HyperCodeCredentials {
        let path = self.credentials_path();
        if !path.exists() {
            return HyperCodeCredentials::default();
        }
        match fs::read_to_string(&path) {
            Ok(contents) => match toml::from_str(&contents) {
                Ok(cfg) => cfg,
                Err(e) => {
                    eprintln!("Warning: failed to parse {}: {}", path.display(), e);
                    HyperCodeCredentials::default()
                }
            },
            Err(e) => {
                eprintln!("Warning: failed to read {}: {}", path.display(), e);
                HyperCodeCredentials::default()
            }
        }
    }

    /// Save configuration to disk.
    pub fn save(&self, cfg: &PersistedConfig) -> Result<(), String> {
        // Create directory if it doesn't exist
        if !self.dir.exists() {
            fs::create_dir_all(&self.dir).map_err(|e| {
                format!(
                    "Failed to create config directory {}: {}",
                    self.dir.display(),
                    e
                )
            })?;
        }

        #[cfg(unix)]
        {
            let perms = fs::Permissions::from_mode(0o700);
            fs::set_permissions(&self.dir, perms).map_err(|e| {
                format!("Failed to set permissions on {}: {}", self.dir.display(), e)
            })?;
        }

        // Write settings
        let settings_toml = toml::to_string_pretty(&cfg.settings)
            .map_err(|e| format!("Failed to serialize settings: {}", e))?;
        write_secure_file(&self.config_path(), &settings_toml)?;

        // Write credentials
        let creds_toml = toml::to_string_pretty(&cfg.credentials)
            .map_err(|e| format!("Failed to serialize credentials: {}", e))?;
        write_secure_file(&self.credentials_path(), &creds_toml)?;

        Ok(())
    }

    /// Check if a key is a secret (should be stored in credentials file).
    pub fn is_secret_key(key: &str) -> bool {
        let normalized = normalize_key(key);
        matches!(
            normalized.as_str(),
            "openai_api_key"
                | "anthropic_api_key"
                | "gemini_api_key"
                | "antigravity_api_key"
                | "local_api_key"
                | "gateway_api_key"
                | "custom_api_key"
        )
    }

    /// Set a configuration key.
    pub fn set_key(&self, key: &str, value: &str) -> Result<PersistedConfig, String> {
        let key = normalize_key(key);
        let value = value.trim();

        if value.is_empty() {
            return Err(format!("Value for '{}' cannot be empty", key));
        }

        let mut cfg = self.load()?;

        match key.as_str() {
            "default_model" => cfg.settings.default_model = value.to_string(),
            "editor_model" => cfg.settings.editor_model = Some(value.to_string()),
            "compaction_model" => cfg.settings.compaction_model = Some(value.to_string()),
            "approval_mode" => {
                let mode = validate_approval_mode(value)?;
                cfg.settings.approval_mode = approval_mode_to_str(mode).to_string();
            }
            // Legacy slot names are translated into endpoint upserts so
            // every historical write path keeps working against the
            // provider-based store.
            "local_url" => {
                let url = validate_endpoint_url(value)?;
                upsert_slot_url(&mut cfg, "local", url, "local");
            }
            "gateway_url" => {
                let url = validate_endpoint_url(value)?;
                upsert_slot_url(&mut cfg, "gateway", url, "gateway");
            }
            "custom_base_url" => {
                let url = validate_endpoint_url(value)?;
                upsert_slot_url(&mut cfg, "custom", url, "custom");
            }
            "default_endpoint" => cfg.settings.default_endpoint = Some(value.to_string()),
            "effort" => {
                cfg.settings.effort = Some(
                    hyperinfer_core::ReasoningEffort::parse_str(value).ok_or_else(|| {
                        format!(
                            "Invalid reasoning effort '{value}'. Valid levels: minimal, low, medium, high, xhigh, max"
                        )
                    })?,
                );
            }
            "openai_api_key" => cfg.credentials.openai_api_key = Some(value.to_string()),
            "anthropic_api_key" => cfg.credentials.anthropic_api_key = Some(value.to_string()),
            "gemini_api_key" => cfg.credentials.gemini_api_key = Some(value.to_string()),
            "antigravity_api_key" => {
                cfg.credentials.antigravity_api_key = Some(value.to_string());
            }
            "local_api_key" => upsert_slot_key(&mut cfg, "local", value)?,
            "gateway_api_key" => upsert_slot_key(&mut cfg, "gateway", value)?,
            "custom_api_key" => upsert_slot_key(&mut cfg, "custom", value)?,
            _ if key.starts_with("memory.") => {
                let subkey = &key["memory.".len()..];
                match subkey {
                    "enabled" => {
                        cfg.settings.memory.enabled = parse_bool(value)?;
                    }
                    "write_approval" => {
                        cfg.settings.memory.write_approval = parse_bool(value)?;
                    }
                    "tier0_token_cap" => {
                        cfg.settings.memory.tier0_token_cap = parse_usize(value)?;
                    }
                    "remote_enabled" => {
                        cfg.settings.memory.remote_enabled = parse_bool(value)?;
                    }
                    "repo_id" => {
                        cfg.settings.memory.repo_id = Some(value.to_string());
                    }
                    "remote_scopes" => {
                        cfg.settings.memory.remote_scopes = value.to_string();
                    }
                    "embedding_model" => {
                        cfg.settings.memory.embedding_model = Some(value.to_string());
                    }
                    "embedding_dimensions" => {
                        cfg.settings.memory.embedding_dimensions = Some(parse_u32(value)?);
                    }
                    "embedding_max_tokens" => {
                        cfg.settings.memory.embedding_max_tokens = Some(parse_u32(value)?);
                    }
                    _ => {
                        return Err(format!("Unknown configuration key: {}", key));
                    }
                }
            }
            _ if key.starts_with("compaction.") => {
                let subkey = &key["compaction.".len()..];
                match subkey {
                    "ratio" | "compaction_ratio" => {
                        let ratio: f64 = value
                            .trim()
                            .parse()
                            .map_err(|_| format!("Invalid float value for {}: '{}'", key, value))?;
                        if !(0.1..=0.98).contains(&ratio) {
                            return Err(format!(
                                "Invalid compaction.ratio '{}': must be between 0.1 and 0.98",
                                value
                            ));
                        }
                        cfg.settings.compaction.compaction_ratio = ratio;
                    }
                    "max_context_tokens" => {
                        cfg.settings.compaction.max_context_tokens = parse_usize(value)?;
                    }
                    "keep_recent_messages" => {
                        cfg.settings.compaction.keep_recent_messages = parse_usize(value)?;
                    }
                    "max_old_tool_output_chars" => {
                        cfg.settings.compaction.max_old_tool_output_chars = parse_usize(value)?;
                    }
                    "auto_model_budget" => {
                        cfg.settings.compaction.auto_model_budget = parse_bool(value)?;
                    }
                    _ => return Err(format!("Unknown configuration key: {}", key)),
                }
            }
            _ => return Err(format!("Unknown configuration key: {}", key)),
        }

        self.save(&cfg)?;
        Ok(cfg)
    }

    /// Unset a configuration key.
    pub fn unset_key(&self, key: &str) -> Result<PersistedConfig, String> {
        let key = normalize_key(key);
        let mut cfg = self.load()?;

        match key.as_str() {
            "default_model" => cfg.settings.default_model = String::new(),
            "editor_model" => cfg.settings.editor_model = None,
            "compaction_model" => cfg.settings.compaction_model = None,
            "approval_mode" => cfg.settings.approval_mode = String::new(),
            // Legacy slot names: unsetting a URL removes the endpoint
            // record whole; unsetting a key clears just that field.
            "local_url" => {
                remove_endpoint(&mut cfg, "local")?;
            }
            "gateway_url" => {
                remove_endpoint(&mut cfg, "gateway")?;
            }
            "custom_base_url" => {
                remove_endpoint(&mut cfg, "custom")?;
            }
            "default_endpoint" => cfg.settings.default_endpoint = None,
            "effort" => cfg.settings.effort = None,
            "openai_api_key" => cfg.credentials.openai_api_key = None,
            "anthropic_api_key" => cfg.credentials.anthropic_api_key = None,
            "gemini_api_key" => cfg.credentials.gemini_api_key = None,
            "antigravity_api_key" => cfg.credentials.antigravity_api_key = None,
            "local_api_key" => clear_slot_key(&mut cfg, "local"),
            "gateway_api_key" => clear_slot_key(&mut cfg, "gateway"),
            "custom_api_key" => clear_slot_key(&mut cfg, "custom"),
            _ if key.starts_with("memory.") => {
                let subkey = &key["memory.".len()..];
                match subkey {
                    "enabled" => cfg.settings.memory.enabled = true,
                    "write_approval" => cfg.settings.memory.write_approval = true,
                    "tier0_token_cap" => cfg.settings.memory.tier0_token_cap = 800,
                    "remote_enabled" => cfg.settings.memory.remote_enabled = true,
                    "repo_id" => cfg.settings.memory.repo_id = None,
                    "remote_scopes" => cfg.settings.memory.remote_scopes = "repo,team".to_string(),
                    "embedding_model" => cfg.settings.memory.embedding_model = None,
                    "embedding_dimensions" => cfg.settings.memory.embedding_dimensions = None,
                    "embedding_max_tokens" => cfg.settings.memory.embedding_max_tokens = None,
                    _ => return Err(format!("Unknown configuration key: {}", key)),
                }
            }
            _ if key.starts_with("compaction.") => {
                let defaults = crate::context::CompactionConfig::default();
                let subkey = &key["compaction.".len()..];
                match subkey {
                    "ratio" | "compaction_ratio" => {
                        cfg.settings.compaction.compaction_ratio = defaults.compaction_ratio;
                    }
                    "max_context_tokens" => {
                        cfg.settings.compaction.max_context_tokens = defaults.max_context_tokens;
                    }
                    "keep_recent_messages" => {
                        cfg.settings.compaction.keep_recent_messages =
                            defaults.keep_recent_messages;
                    }
                    "max_old_tool_output_chars" => {
                        cfg.settings.compaction.max_old_tool_output_chars =
                            defaults.max_old_tool_output_chars;
                    }
                    "auto_model_budget" => {
                        cfg.settings.compaction.auto_model_budget = defaults.auto_model_budget;
                    }
                    _ => return Err(format!("Unknown configuration key: {}", key)),
                }
            }
            _ => return Err(format!("Unknown configuration key: {}", key)),
        }

        self.save(&cfg)?;
        Ok(cfg)
    }

    /// Get a redacted view of the configuration (safe for display).
    pub fn redacted_view(&self) -> Result<RedactedConfigView, String> {
        self.redacted_view_with_env(|key| env::var(key).ok())
    }

    /// Get a redacted view with custom env lookup.
    pub fn redacted_view_with_env<F: Fn(&str) -> Option<String>>(
        &self,
        env_lookup: F,
    ) -> Result<RedactedConfigView, String> {
        let cfg = self.load()?;

        // Filter out empty/whitespace-only env values so they don't override persisted config
        let non_empty_env = |k: &str| env_lookup(k).filter(|s| !s.trim().is_empty());

        // Determine effective values with env overrides
        let default_model =
            non_empty_env("HYPERCODE_MODEL").unwrap_or_else(|| cfg.settings.default_model.clone());
        let editor_model =
            non_empty_env("HYPERCODE_EDITOR_MODEL").or(cfg.settings.editor_model.clone());
        let compaction_model =
            non_empty_env("HYPERCODE_COMPACTION_MODEL").or(cfg.settings.compaction_model.clone());
        let approval_mode = non_empty_env("HYPERCODE_APPROVAL_MODE")
            .unwrap_or_else(|| cfg.settings.approval_mode.clone());
        let effort = non_empty_env("HYPERCODE_EFFORT")
            .and_then(|s| hyperinfer_core::ReasoningEffort::parse_str(&s))
            .or(cfg.settings.effort);

        // Named endpoints drive the local/gateway/custom slot views (the
        // provider-based store); env overrides win as before.
        let endpoint_view = |name: &str, env_url: Option<String>| -> Option<String> {
            env_url.or_else(|| {
                cfg.settings
                    .endpoints
                    .iter()
                    .find(|e| e.name.eq_ignore_ascii_case(name))
                    .map(|e| e.base_url.trim().to_string())
                    .filter(|u| !u.is_empty())
            })
        };
        let local_url = endpoint_view("local", non_empty_env("HYPERCODE_LOCAL_URL"))
            .unwrap_or_else(|| cfg.settings.local_url.clone());
        let gateway_url = endpoint_view("gateway", non_empty_env("HYPERCODE_GATEWAY_URL"))
            .unwrap_or_else(|| cfg.settings.gateway_url.clone());
        let custom_base_url = endpoint_view("custom", non_empty_env("HYPERCODE_CUSTOM_BASE_URL"))
            .or(cfg.settings.custom_base_url.clone());

        // Legacy slot key statuses: env > legacy credential field > the
        // endpoint record (where migrated keys live).
        let slot_key = |name: &str| -> Option<String> {
            cfg.settings
                .endpoints
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(name))
                .and_then(|e| e.api_key.clone())
        };
        let local_file_key = cfg
            .credentials
            .local_api_key
            .clone()
            .or_else(|| slot_key("local"));
        let gateway_file_key = cfg
            .credentials
            .gateway_api_key
            .clone()
            .or_else(|| slot_key("gateway"));
        let custom_file_key = cfg
            .credentials
            .custom_api_key
            .clone()
            .or_else(|| slot_key("custom"));

        // Build provider status
        let providers = RedactedProviders {
            openai: self.provider_status(
                "openai",
                &cfg.credentials.openai_api_key,
                non_empty_env("OPENAI_API_KEY"),
            ),
            anthropic: self.provider_status(
                "anthropic",
                &cfg.credentials.anthropic_api_key,
                non_empty_env("ANTHROPIC_API_KEY"),
            ),
            gemini: self.provider_status(
                "gemini",
                &cfg.credentials.gemini_api_key,
                non_empty_env("GEMINI_API_KEY"),
            ),
            antigravity: self.provider_status(
                "antigravity",
                &cfg.credentials.antigravity_api_key,
                non_empty_env("ANTIGRAVITY_API_KEY"),
            ),
            local: self.provider_status(
                "local",
                &local_file_key,
                non_empty_env("HYPERCODE_LOCAL_API_KEY"),
            ),
            gateway: self.provider_status(
                "gateway",
                &gateway_file_key,
                non_empty_env("HYPERCODE_GATEWAY_API_KEY"),
            ),
            custom: self.provider_status(
                "custom",
                &custom_file_key,
                non_empty_env("HYPERCODE_CUSTOM_API_KEY"),
            ),
        };

        // Named-endpoint status list (masked keys only).
        let endpoints: Vec<EndpointStatus> = cfg
            .settings
            .endpoints
            .iter()
            .map(|ep| EndpointStatus {
                name: ep.name.clone(),
                base_url: ep.base_url.clone(),
                kind: ep.kind.clone().unwrap_or_else(|| "custom".to_string()),
                api_key_configured: ep
                    .api_key
                    .as_deref()
                    .map(|k| !k.trim().is_empty())
                    .unwrap_or(false),
                masked_key: ep
                    .api_key
                    .as_deref()
                    .filter(|k| !k.trim().is_empty())
                    .map(mask_secret),
            })
            .collect();

        Ok(RedactedConfigView {
            default_model,
            editor_model,
            compaction_model,
            approval_mode,
            local_url,
            gateway_url,
            custom_base_url,
            endpoints,
            default_endpoint: cfg.settings.default_endpoint.clone(),
            effort,
            providers,
        })
    }

    fn provider_status(
        &self,
        _name: &str,
        file_key: &Option<String>,
        env_key: Option<String>,
    ) -> ProviderSecretStatus {
        if let Some(key) = env_key {
            ProviderSecretStatus {
                configured: true,
                source: "env".to_string(),
                masked_key: Some(mask_secret(&key)),
            }
        } else if let Some(key) = file_key {
            ProviderSecretStatus {
                configured: true,
                source: "file".to_string(),
                masked_key: Some(mask_secret(key)),
            }
        } else {
            ProviderSecretStatus {
                configured: false,
                source: "none".to_string(),
                masked_key: None,
            }
        }
    }
}

fn normalize_key(key: &str) -> String {
    key.to_lowercase().replace('-', "_")
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(format!("Invalid boolean value: {}", value)),
    }
}

fn parse_usize(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("Invalid usize value: {}", value))
}

fn parse_u32(value: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .map_err(|_| format!("Invalid u32 value: {}", value))
}

fn write_secure_file(path: &Path, contents: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("Failed to open {} for writing: {}", path.display(), e))?;
        file.write_all(contents.as_bytes())
            .map_err(|e| format!("Failed to write {}: {}", path.display(), e))?;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, perms)
            .map_err(|e| format!("Failed to set permissions on {}: {}", path.display(), e))?;
    }

    #[cfg(not(unix))]
    {
        fs::write(path, contents)
            .map_err(|e| format!("Failed to write {}: {}", path.display(), e))?;
    }

    Ok(())
}

/// CLI configuration overrides.
#[derive(Debug, Clone, Default)]
pub struct CliConfigOverrides {
    pub model: Option<String>,
    pub editor_model: Option<String>,
    pub compaction_model: Option<String>,
    pub approval_mode: Option<ApprovalMode>,
    pub local_url: Option<String>,
    pub effort: Option<hyperinfer_core::ReasoningEffort>,
}

/// One resolved OpenAI-compatible endpoint for the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveEndpoint {
    pub name: String,
    pub base_url: String,
    pub api_key: Option<String>,
    /// Coarse category: `local` | `gateway` | `custom`.
    pub kind: String,
    /// Extra request headers (e.g. `x-opencode-session` for OpenCode Go).
    pub headers: std::collections::HashMap<String, String>,
    /// `"file"` when it comes from the persisted endpoint store, `"env"`
    /// when an environment override created or replaced it this session.
    pub source: &'static str,
}

/// Pick the endpoint bare model ids route to: an explicit
/// `default_endpoint` (case-insensitive) beats the kind priority
/// `local → gateway → custom` (insertion order within a kind).
pub fn pick_default_endpoint<'a>(
    endpoints: &'a [EffectiveEndpoint],
    explicit: Option<&str>,
) -> Option<&'a EffectiveEndpoint> {
    if let Some(name) = explicit.map(str::trim).filter(|n| !n.is_empty()) {
        let lowered = name.to_ascii_lowercase();
        if let Some(found) = endpoints
            .iter()
            .find(|e| e.name.to_ascii_lowercase() == lowered)
        {
            return Some(found);
        }
    }
    endpoints
        .iter()
        .find(|e| e.kind == "local")
        .or_else(|| endpoints.iter().find(|e| e.kind == "gateway"))
        .or_else(|| endpoints.first())
}

/// Effective runtime configuration after resolving all sources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveRuntimeConfig {
    pub model: Option<String>,
    pub editor_model: Option<String>,
    pub compaction_model: Option<String>,
    pub approval_mode: ApprovalMode,
    /// Named OpenAI-compatible endpoints — the provider-based store that
    /// replaced the legacy `local_url`/`gateway_url`/`custom_base_url`
    /// single-URL slots.
    pub endpoints: Vec<EffectiveEndpoint>,
    /// The endpoint bare model ids route to (`providers use <name>`).
    pub default_endpoint: Option<String>,
    /// Resolved reasoning effort level (CLI > `HYPERCODE_EFFORT` > persisted).
    pub effort: Option<hyperinfer_core::ReasoningEffort>,
    pub credentials: HyperCodeCredentials,
}

/// Resolve effective configuration from all sources.
///
/// Precedence: CLI > Env > Persisted > Default
pub fn resolve_effective_config<F: Fn(&str) -> Option<String>>(
    persisted: &PersistedConfig,
    cli: &CliConfigOverrides,
    env_lookup: F,
) -> Result<EffectiveRuntimeConfig, String> {
    // Filter out empty/whitespace-only env values so they don't override persisted config
    let non_empty_env = |k: &str| env_lookup(k).filter(|s| !s.trim().is_empty());

    // Model: CLI > Env > Persisted
    let model = cli
        .model
        .clone()
        .or_else(|| non_empty_env("HYPERCODE_MODEL"))
        .or_else(|| {
            if persisted.settings.default_model.is_empty() {
                None
            } else {
                Some(persisted.settings.default_model.clone())
            }
        });

    let editor_model = cli
        .editor_model
        .clone()
        .or_else(|| non_empty_env("HYPERCODE_EDITOR_MODEL"))
        .or_else(|| persisted.settings.editor_model.clone());

    let compaction_model = cli
        .compaction_model
        .clone()
        .or_else(|| non_empty_env("HYPERCODE_COMPACTION_MODEL"))
        .or_else(|| persisted.settings.compaction_model.clone());

    // Approval mode: CLI > Env > Persisted > Default (SmartSandbox)
    let approval_mode = cli
        .approval_mode
        .or_else(|| {
            non_empty_env("HYPERCODE_APPROVAL_MODE").and_then(|s| validate_approval_mode(&s).ok())
        })
        .or_else(|| {
            if persisted.settings.approval_mode.is_empty() {
                None
            } else {
                validate_approval_mode(&persisted.settings.approval_mode).ok()
            }
        })
        .unwrap_or(ApprovalMode::SmartSandbox);

    // Reasoning effort: CLI > Env > Persisted
    let effort = cli
        .effort
        .or_else(|| {
            non_empty_env("HYPERCODE_EFFORT")
                .and_then(|s| hyperinfer_core::ReasoningEffort::parse_str(&s))
        })
        .or(persisted.settings.effort);

    // Endpoints: the persisted [[endpoints]] store, plus session overrides
    // on the legacy slot names (CLI --local-url and the HYPERCODE_* env
    // vars) that create or replace the correspondingly-named endpoint.
    let mut endpoints: Vec<EffectiveEndpoint> = persisted
        .settings
        .endpoints
        .iter()
        .map(|ep| EffectiveEndpoint {
            name: ep.name.clone(),
            base_url: ep.base_url.trim().to_string(),
            api_key: ep.api_key.clone(),
            kind: ep.kind.clone().unwrap_or_else(|| "custom".to_string()),
            headers: ep.headers.clone().unwrap_or_default(),
            source: "file",
        })
        .collect();
    // Endpoint-record key lookup for the legacy slot credentials below.
    let endpoint_key = |name: &str| -> Option<String> {
        persisted
            .settings
            .endpoints
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .and_then(|e| e.api_key.clone())
    };

    let slot_overrides: Vec<(&str, &str, Option<String>, Option<String>)> = vec![
        (
            "local",
            "local",
            cli.local_url
                .clone()
                .or_else(|| non_empty_env("HYPERCODE_LOCAL_URL")),
            non_empty_env("HYPERCODE_LOCAL_API_KEY"),
        ),
        (
            "gateway",
            "gateway",
            non_empty_env("HYPERCODE_GATEWAY_URL"),
            non_empty_env("HYPERCODE_GATEWAY_API_KEY"),
        ),
        (
            "custom",
            "custom",
            non_empty_env("HYPERCODE_CUSTOM_BASE_URL"),
            non_empty_env("HYPERCODE_CUSTOM_API_KEY"),
        ),
    ];
    for (name, kind, url, key) in slot_overrides {
        if let Some(url) = url {
            let url = validate_endpoint_url(&url)?;
            if let Some(existing) = endpoints
                .iter_mut()
                .find(|e| e.name.eq_ignore_ascii_case(name))
            {
                existing.base_url = url;
                existing.kind = kind.to_string();
                existing.source = "env";
                if let Some(key) = key.clone() {
                    existing.api_key = Some(key);
                }
            } else {
                endpoints.push(EffectiveEndpoint {
                    name: name.to_string(),
                    base_url: url,
                    api_key: key.clone(),
                    kind: kind.to_string(),
                    headers: Default::default(),
                    source: "env",
                });
            }
        } else if let Some(key) = key {
            // Key-only override applies when the endpoint already exists.
            if let Some(existing) = endpoints
                .iter_mut()
                .find(|e| e.name.eq_ignore_ascii_case(name))
            {
                existing.api_key = Some(key);
            }
        }
    }

    // Credentials: Env > Persisted (legacy fields, then endpoint records —
    // the endpoint store holds the migrated slot keys).
    let credentials = HyperCodeCredentials {
        openai_api_key: non_empty_env("OPENAI_API_KEY")
            .or(persisted.credentials.openai_api_key.clone()),
        anthropic_api_key: non_empty_env("ANTHROPIC_API_KEY")
            .or(persisted.credentials.anthropic_api_key.clone()),
        gemini_api_key: non_empty_env("GEMINI_API_KEY")
            .or(persisted.credentials.gemini_api_key.clone()),
        antigravity_api_key: non_empty_env("ANTIGRAVITY_API_KEY")
            .or(persisted.credentials.antigravity_api_key.clone()),
        local_api_key: non_empty_env("HYPERCODE_LOCAL_API_KEY")
            .or(persisted.credentials.local_api_key.clone())
            .or_else(|| endpoint_key("local")),
        gateway_api_key: non_empty_env("HYPERCODE_GATEWAY_API_KEY")
            .or(persisted.credentials.gateway_api_key.clone())
            .or_else(|| endpoint_key("gateway")),
        custom_api_key: non_empty_env("HYPERCODE_CUSTOM_API_KEY")
            .or(persisted.credentials.custom_api_key.clone())
            .or_else(|| endpoint_key("custom")),
    };

    Ok(EffectiveRuntimeConfig {
        model,
        editor_model,
        compaction_model,
        approval_mode,
        endpoints,
        default_endpoint: persisted.settings.default_endpoint.clone(),
        effort,
        credentials,
    })
}

/// Build a HyperInferClient from effective configuration.
pub async fn build_client_from_effective(
    eff: &EffectiveRuntimeConfig,
) -> Result<(Arc<HyperInferClient>, String), String> {
    let mut api_keys = std::collections::HashMap::new();

    // Add provider API keys
    if let Some(key) = &eff.credentials.openai_api_key {
        api_keys.insert("openai".to_string(), key.clone());
    }
    if let Some(key) = &eff.credentials.anthropic_api_key {
        api_keys.insert("anthropic".to_string(), key.clone());
    }
    if let Some(key) = &eff.credentials.gemini_api_key {
        api_keys.insert("gemini".to_string(), key.clone());
    }
    if let Some(key) = &eff.credentials.antigravity_api_key {
        api_keys.insert("antigravity".to_string(), key.clone());
    }

    // Register every named endpoint as its own provider so model ids route
    // per prefix (e.g. `nvidia/nemotron-3.5-…`, `local/qwen2.5-coder:latest`).
    let mut detected_model: Option<String> = None;
    let mut default_provider: Option<Provider> = None;
    let default_endpoint = pick_default_endpoint(&eff.endpoints, eff.default_endpoint.as_deref());

    for endpoint in &eff.endpoints {
        let key = endpoint
            .api_key
            .clone()
            .unwrap_or_else(|| format!("endpoint:{}", endpoint.name));
        api_keys.insert(endpoint.name.clone(), key.clone());
        // The default endpoint receives bare (unprefixed) model ids.
        if Some(endpoint.name.as_str()) == default_endpoint.map(|d| d.name.as_str()) {
            default_provider = Some(Provider::Custom(endpoint.name.clone()));
        }
    }

    // Default-model auto-detection keeps its historical scope: probe the
    // DEFAULT endpoint only, with the Ollama-style fallback applying only
    // to local-kind defaults — never injected for remote gateways.
    if let Some(default_ep) = default_endpoint {
        if eff.model.is_none() {
            let timeout = std::time::Duration::from_secs(3);
            let key = default_ep.api_key.as_deref().map(|k| k.to_string());
            let headers: Vec<(String, String)> = default_ep
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            match crate::models::discover_endpoint_models_with_headers(
                &default_ep.base_url,
                key.as_deref(),
                &default_ep.name,
                timeout,
                &headers,
            )
            .await
            {
                Ok(models) if !models.is_empty() => {
                    detected_model = Some(models[0].id.clone());
                }
                _ => {
                    if default_ep.kind == "local" {
                        detected_model = Some("qwen2.5-coder:latest".to_string());
                    }
                }
            }
        }
    }

    // Detect cloud providers and set appropriate default models
    if eff.credentials.antigravity_api_key.is_some() {
        detected_model.get_or_insert("antigravity/gemini-2.5-pro".to_string());
        default_provider.get_or_insert(Provider::Antigravity);
    }
    if eff.credentials.anthropic_api_key.is_some() {
        detected_model.get_or_insert("claude-3-5-sonnet-20241022".to_string());
        default_provider.get_or_insert(Provider::Anthropic);
    }
    if eff.credentials.openai_api_key.is_some() {
        detected_model.get_or_insert("gpt-4o".to_string());
        default_provider.get_or_insert(Provider::OpenAI);
    }
    if eff.credentials.gemini_api_key.is_some() {
        detected_model.get_or_insert("gemini-2.5-pro".to_string());
        default_provider.get_or_insert(Provider::Gemini);
    }

    if api_keys.is_empty() {
        return Err(
            "No API keys configured. Set OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY, or \
             ANTIGRAVITY_API_KEY environment variables, or run 'hypercode providers add' to \
             connect a local or remote provider."
                .to_string(),
        );
    }

    let config = Config {
        api_keys,
        routing_rules: vec![],
        quotas: HashMap::new(),
        model_aliases: HashMap::new(),
        default_provider,
    };

    let client = HyperInferClient::new_local(config)
        .await
        .map_err(|e| format!("Failed to create HyperInferClient: {}", e))?;

    // Register one OpenAI-compatible provider per endpoint (carrying any
    // preset-mandated extra headers).
    for endpoint in &eff.endpoints {
        let normalized = normalize_endpoint_url(&endpoint.base_url);
        let headers: Vec<(String, String)> = endpoint
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let provider =
            OpenAiProvider::with_name_base_url_and_headers(&endpoint.name, &normalized, headers)
                .map_err(|e| {
                    format!(
                        "Failed to create OpenAI provider for {}: {}",
                        endpoint.base_url, e
                    )
                })?;
        client.register_provider(provider).await;
    }

    // Select final model
    let final_model = eff
        .model
        .clone()
        .or(detected_model)
        .unwrap_or_else(|| "gpt-4o".to_string());

    Ok((Arc::new(client), final_model))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_save_and_load_permissions() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::new(tmp.path().to_path_buf());

        let cfg = PersistedConfig {
            settings: HyperCodeSettings {
                default_model: "gpt-4o".to_string(),
                ..Default::default()
            },
            credentials: HyperCodeCredentials {
                openai_api_key: Some("sk-test-123".to_string()),
                ..Default::default()
            },
        };

        store.save(&cfg).unwrap();

        // Verify round-trip
        let loaded = store.load().unwrap();
        assert_eq!(loaded.settings.default_model, "gpt-4o");
        assert_eq!(
            loaded.credentials.openai_api_key,
            Some("sk-test-123".to_string())
        );

        // Verify permissions on Unix
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let dir_perms = fs::metadata(tmp.path()).unwrap().permissions().mode();
            assert_eq!(dir_perms & 0o777, 0o700);

            let settings_perms = fs::metadata(store.config_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(settings_perms & 0o777, 0o600);

            let creds_perms = fs::metadata(store.credentials_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(creds_perms & 0o777, 0o600);
        }
    }

    #[test]
    fn test_set_unset_and_normalization() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::new(tmp.path().to_path_buf());

        // Set API key
        let cfg = store.set_key("openai-api-key", "sk-test-abc").unwrap();
        assert_eq!(
            cfg.credentials.openai_api_key,
            Some("sk-test-abc".to_string())
        );

        // Set model
        let cfg = store.set_key("default-model", "gpt-4o").unwrap();
        assert_eq!(cfg.settings.default_model, "gpt-4o");

        // Set approval mode
        let cfg = store.set_key("approval-mode", "auto").unwrap();
        assert_eq!(cfg.settings.approval_mode, "auto");

        // Unset
        let cfg = store.unset_key("openai-api-key").unwrap();
        assert!(cfg.credentials.openai_api_key.is_none());

        // Unknown key
        let result = store.set_key("unknown-key", "value");
        assert!(result.is_err());

        // Invalid approval mode
        let result = store.set_key("approval-mode", "invalid");
        assert!(result.is_err());
    }

    #[test]
    fn test_url_validation() {
        // Valid URLs
        assert!(validate_endpoint_url("http://127.0.0.1:11434/v1").is_ok());
        assert!(validate_endpoint_url("https://api.example.com/v1").is_ok());

        // Invalid URLs
        assert!(validate_endpoint_url("ftp://example.com").is_err());
        assert!(validate_endpoint_url("file:///etc/passwd").is_err());
        assert!(validate_endpoint_url("http://user:pass@localhost:8000").is_err());
        assert!(validate_endpoint_url("not-a-url").is_err());
    }

    #[test]
    fn test_env_override_and_redaction() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::new(tmp.path().to_path_buf());

        // Persist a file key
        store.set_key("openai-api-key", "sk-file-key-123").unwrap();

        // Create env override
        let env_lookup = |key: &str| -> Option<String> {
            if key == "OPENAI_API_KEY" {
                Some("sk-env-key-456".to_string())
            } else {
                None
            }
        };

        let view = store.redacted_view_with_env(env_lookup).unwrap();

        // Env should override file
        assert_eq!(view.providers.openai.source, "env");
        assert_eq!(
            view.providers.openai.masked_key,
            Some(mask_secret("sk-env-key-456"))
        );

        // Serialize to JSON and verify no raw keys
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("sk-file-key-123"));
        assert!(!json.contains("sk-env-key-456"));
    }

    #[test]
    fn test_is_secret_key_normalization() {
        // Both kebab-case and snake_case should be recognized as secret keys
        assert!(ConfigStore::is_secret_key("openai-api-key"));
        assert!(ConfigStore::is_secret_key("OPENAI_API_KEY"));
        assert!(ConfigStore::is_secret_key("openai_api_key"));
        assert!(ConfigStore::is_secret_key("anthropic-api-key"));
        assert!(ConfigStore::is_secret_key("ANTHROPIC_API_KEY"));
        assert!(ConfigStore::is_secret_key("gemini-api-key"));
        assert!(ConfigStore::is_secret_key("GEMINI_API_KEY"));
        assert!(ConfigStore::is_secret_key("antigravity-api-key"));
        assert!(ConfigStore::is_secret_key("ANTIGRAVITY_API_KEY"));
        assert!(ConfigStore::is_secret_key("local-api-key"));
        assert!(ConfigStore::is_secret_key("LOCAL_API_KEY"));
        assert!(ConfigStore::is_secret_key("gateway-api-key"));
        assert!(ConfigStore::is_secret_key("GATEWAY_API_KEY"));
        assert!(ConfigStore::is_secret_key("custom-api-key"));
        assert!(ConfigStore::is_secret_key("CUSTOM_API_KEY"));

        // Non-secret keys should not match
        assert!(!ConfigStore::is_secret_key("default-model"));
        assert!(!ConfigStore::is_secret_key("DEFAULT_MODEL"));
        assert!(!ConfigStore::is_secret_key("approval-mode"));
        assert!(!ConfigStore::is_secret_key("APPROVAL_MODE"));
    }

    #[test]
    fn test_normalize_endpoint_url() {
        // Strips trailing /v1
        assert_eq!(
            normalize_endpoint_url("http://127.0.0.1:11434/v1"),
            "http://127.0.0.1:11434"
        );
        // Strips trailing /v1/
        assert_eq!(
            normalize_endpoint_url("http://127.0.0.1:11434/v1/"),
            "http://127.0.0.1:11434"
        );
        // No /v1, just trailing slash
        assert_eq!(
            normalize_endpoint_url("http://127.0.0.1:11434/"),
            "http://127.0.0.1:11434"
        );
        // No /v1, no trailing slash
        assert_eq!(
            normalize_endpoint_url("http://127.0.0.1:11434"),
            "http://127.0.0.1:11434"
        );
        // HTTPS
        assert_eq!(
            normalize_endpoint_url("https://api.example.com"),
            "https://api.example.com"
        );
    }

    #[tokio::test]
    async fn test_build_client_auto_selects_first_model() {
        // Mock server that serves /v1/models
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "data": [
                        { "id": "first-model" },
                        { "id": "second-model" }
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
            approval_mode: ApprovalMode::AutoApprove,
            endpoints: vec![EffectiveEndpoint {
                name: "local".to_string(),
                base_url: url,
                api_key: None,
                kind: "local".to_string(),
                headers: Default::default(),
                source: "file",
            }],
            default_endpoint: None,
            effort: None,
            credentials: HyperCodeCredentials {
                openai_api_key: None,
                anthropic_api_key: None,
                gemini_api_key: None,
                antigravity_api_key: None,
                local_api_key: None,
                gateway_api_key: None,
                custom_api_key: None,
            },
        };

        let (client, model) = build_client_from_effective(&effective).await.unwrap();
        assert_eq!(model, "first-model");
        // Client should be built successfully
        let _ = client;
    }

    fn endpoint(name: &str, base_url: &str) -> EndpointConfig {
        EndpointConfig {
            name: name.to_string(),
            base_url: base_url.to_string(),
            api_key: None,
            kind: None,
            headers: None,
        }
    }

    #[test]
    fn test_validate_endpoint_name() {
        for good in ["ollama", "nim", "opencode-go", "local", "gateway"] {
            assert!(validate_endpoint_name(good).is_ok(), "{good} rejected");
        }
        for bad in [
            "",
            "   ",
            "a/b",
            "OpenAI",
            "ANTHROPIC",
            "Other",
            "gem ini",
            "back\\slash",
        ] {
            assert!(
                validate_endpoint_name(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn test_upsert_endpoint_field_merge_keeps_unpassed_fields() {
        let mut cfg = PersistedConfig::default();
        let mut first = endpoint("ollama", "http://127.0.0.1:11434");
        first.api_key = Some("secret".to_string());
        first.kind = Some("local".to_string());
        upsert_endpoint(&mut cfg, first).unwrap();

        // Re-add with ONLY a new URL: key and kind must survive.
        upsert_endpoint(&mut cfg, endpoint("ollama", "http://localhost:11434")).unwrap();

        assert_eq!(cfg.settings.endpoints.len(), 1);
        let ep = &cfg.settings.endpoints[0];
        assert_eq!(ep.base_url, "http://localhost:11434");
        assert_eq!(ep.api_key.as_deref(), Some("secret"));
        assert_eq!(ep.kind.as_deref(), Some("local"));
    }

    #[test]
    fn test_upsert_endpoint_validates_and_appends() {
        let mut cfg = PersistedConfig::default();
        assert!(upsert_endpoint(&mut cfg, endpoint("OpenAI", "https://x")).is_err());
        assert!(
            cfg.settings.endpoints.is_empty(),
            "rejected name must not append"
        );

        upsert_endpoint(
            &mut cfg,
            endpoint("nim", "https://integrate.api.nvidia.com/v1"),
        )
        .unwrap();
        assert_eq!(cfg.settings.endpoints.len(), 1);
        assert_eq!(cfg.settings.endpoints[0].name, "nim");

        // Case-insensitive match on re-add.
        let mut second = endpoint("NIM", "https://override");
        second.api_key = Some("nvapi-x".to_string());
        upsert_endpoint(&mut cfg, second).unwrap();
        assert_eq!(cfg.settings.endpoints.len(), 1, "case-insensitive upsert");
        assert_eq!(cfg.settings.endpoints[0].base_url, "https://override");
    }

    #[test]
    fn test_remove_endpoint_clears_default() {
        let mut cfg = PersistedConfig::default();
        upsert_endpoint(&mut cfg, endpoint("ollama", "http://127.0.0.1:11434")).unwrap();
        cfg.settings.default_endpoint = Some("ollama".to_string());

        assert!(remove_endpoint(&mut cfg, "OLLAMA").unwrap());
        assert!(cfg.settings.endpoints.is_empty());
        assert_eq!(
            cfg.settings.default_endpoint, None,
            "removing the default endpoint must clear the default setting"
        );

        assert!(!remove_endpoint(&mut cfg, "ollama").unwrap());
    }

    fn legacy_config() -> PersistedConfig {
        PersistedConfig {
            settings: HyperCodeSettings {
                local_url: "http://127.0.0.1:11434".to_string(),
                gateway_url: "https://gw.example.com".to_string(),
                custom_base_url: Some("https://compat.example.com".to_string()),
                ..Default::default()
            },
            credentials: HyperCodeCredentials {
                local_api_key: None,
                gateway_api_key: Some("gw-key".to_string()),
                custom_api_key: Some("compat-key".to_string()),
                ..Default::default()
            },
        }
    }

    #[test]
    fn test_migrate_legacy_slots_moves_values_losslessly() {
        let mut cfg = legacy_config();
        let notices = migrate_legacy_slots(&mut cfg.settings, &mut cfg.credentials);

        assert_eq!(notices.len(), 3, "one notice per legacy slot: {notices:?}");
        let by_name = |cfg: &PersistedConfig, name: &str| {
            cfg.settings
                .endpoints
                .iter()
                .find(|e| e.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("endpoint {name} missing"))
        };

        let local = by_name(&cfg, "local");
        assert_eq!(local.base_url, "http://127.0.0.1:11434");
        assert_eq!(local.api_key, None);
        assert_eq!(local.kind.as_deref(), Some("local"));

        let gateway = by_name(&cfg, "gateway");
        assert_eq!(gateway.base_url, "https://gw.example.com");
        assert_eq!(gateway.api_key.as_deref(), Some("gw-key"));
        assert_eq!(gateway.kind.as_deref(), Some("gateway"));

        let custom = by_name(&cfg, "custom");
        assert_eq!(custom.base_url, "https://compat.example.com");
        assert_eq!(custom.api_key.as_deref(), Some("compat-key"));
        assert_eq!(custom.kind.as_deref(), Some("custom"));

        // Legacy fields and credentials are consumed — one source of truth.
        assert!(cfg.settings.local_url.is_empty());
        assert!(cfg.settings.gateway_url.is_empty());
        assert_eq!(cfg.settings.custom_base_url, None);
        assert_eq!(cfg.credentials.local_api_key, None);
        assert_eq!(cfg.credentials.gateway_api_key, None);
        assert_eq!(cfg.credentials.custom_api_key, None);
    }

    #[test]
    fn test_migrate_legacy_slots_idempotent_and_existing_endpoints_win() {
        let mut cfg = legacy_config();
        // A pre-existing endpoint named like a legacy slot must not be
        // overwritten by stale legacy values.
        upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "local".to_string(),
                base_url: "http://my-ollama:11434".to_string(),
                api_key: Some("fresh".to_string()),
                kind: Some("local".to_string()),
                headers: None,
            },
        )
        .unwrap();
        let before = cfg
            .settings
            .endpoints
            .iter()
            .find(|e| e.name == "local")
            .cloned()
            .unwrap();

        let mut notices = migrate_legacy_slots(&mut cfg.settings, &mut cfg.credentials);
        // local's legacy value is consumed, but its endpoint record wins.
        assert_eq!(cfg.settings.endpoints.len(), 3, "notices: {notices:?}");
        let local = cfg
            .settings
            .endpoints
            .iter()
            .find(|e| e.name == "local")
            .unwrap();
        assert_eq!(local.base_url, before.base_url, "existing endpoint wins");
        assert_eq!(local.api_key, before.api_key);
        assert!(cfg.settings.local_url.is_empty(), "legacy field cleared");

        // Second run: nothing left to migrate.
        notices = migrate_legacy_slots(&mut cfg.settings, &mut cfg.credentials);
        assert!(notices.is_empty(), "migration must be idempotent");
    }

    #[test]
    fn test_load_migrates_and_persists() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(tmp.path().to_path_buf());

        // Seed a legacy config file pair.
        std::fs::create_dir_all(tmp.path()).unwrap();
        std::fs::write(
            store.config_path(),
            "local_url = \"http://127.0.0.1:11434\"\n",
        )
        .unwrap();
        std::fs::write(store.credentials_path(), "local_api_key = \"topsecret\"\n").unwrap();

        let cfg = store.load().expect("load");
        let local = cfg
            .settings
            .endpoints
            .iter()
            .find(|e| e.name == "local")
            .expect("migrated endpoint");
        assert_eq!(local.base_url, "http://127.0.0.1:11434");
        assert_eq!(local.api_key.as_deref(), Some("topsecret"));

        // The migration must be persisted back: settings file carries the
        // moved key, credentials file no longer does.
        let settings_disk = std::fs::read_to_string(store.config_path()).unwrap();
        assert!(settings_disk.contains("[[endpoints]]"), "{settings_disk}");
        assert!(
            settings_disk.contains("topsecret"),
            "key must live in config.toml now"
        );
        assert!(!settings_disk.contains("local_url"));
        let creds_disk = std::fs::read_to_string(store.credentials_path()).unwrap();
        assert!(!creds_disk.contains("topsecret"), "credential consumed");

        // Idempotent on reload.
        let cfg2 = store.load().expect("reload");
        assert_eq!(
            cfg2.settings.endpoints.len(),
            1,
            "second load must not duplicate"
        );
    }

    #[test]
    fn test_save_writes_settings_before_credentials_crash_safe_ordering() {
        // RF2: if the credentials write fails after settings are written,
        // a migrated key must remain recoverable from config.toml (never
        // lose it between the two files).
        let tmp = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(tmp.path().to_path_buf());

        // Force the credentials write to fail: a directory sits where the
        // credentials file must be created.
        fs::create_dir_all(store.credentials_path()).unwrap();

        let mut cfg = PersistedConfig {
            settings: HyperCodeSettings {
                local_url: "http://127.0.0.1:11434".to_string(),
                ..Default::default()
            },
            credentials: HyperCodeCredentials {
                local_api_key: Some("crash-safe-key".to_string()),
                ..Default::default()
            },
        };
        let notices = migrate_legacy_slots(&mut cfg.settings, &mut cfg.credentials);
        assert_eq!(notices.len(), 1);

        let result = store.save(&cfg);
        assert!(
            result.is_err(),
            "credentials write must fail against a directory"
        );

        let settings_disk = fs::read_to_string(store.config_path()).unwrap();
        assert!(
            settings_disk.contains("crash-safe-key"),
            "moved key must be durable in config.toml before credentials are rewritten: {settings_disk}"
        );
    }

    #[test]
    fn test_set_key_local_url_upserts_endpoint() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(tmp.path().to_path_buf());

        store
            .set_key("local_url", "http://127.0.0.1:11434")
            .unwrap();
        let cfg = store.load().unwrap();
        assert!(
            cfg.settings.local_url.is_empty(),
            "legacy field must not be written back"
        );
        let local = cfg
            .settings
            .endpoints
            .iter()
            .find(|e| e.name == "local")
            .expect("endpoint upserted");
        assert_eq!(local.base_url, "http://127.0.0.1:11434");
        assert_eq!(local.kind.as_deref(), Some("local"));

        // Field granularity: setting the api key keeps the URL.
        store.set_key("local_api_key", "k3y").unwrap();
        let cfg = store.load().unwrap();
        let local = cfg
            .settings
            .endpoints
            .iter()
            .find(|e| e.name == "local")
            .unwrap();
        assert_eq!(local.base_url, "http://127.0.0.1:11434");
        assert_eq!(local.api_key.as_deref(), Some("k3y"));

        // Unset the URL → the endpoint record is removed whole.
        store.unset_key("local_url").unwrap();
        let cfg = store.load().unwrap();
        assert!(!cfg.settings.endpoints.iter().any(|e| e.name == "local"));
    }

    #[test]
    fn test_set_key_default_endpoint_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(tmp.path().to_path_buf());
        store.set_key("default_endpoint", "ollama").unwrap();
        let cfg = store.load().unwrap();
        assert_eq!(cfg.settings.default_endpoint.as_deref(), Some("ollama"));
        store.unset_key("default_endpoint").unwrap();
        let cfg = store.load().unwrap();
        assert_eq!(cfg.settings.default_endpoint, None);
    }

    fn effective_endpoint(name: &str, base_url: &str, kind: &str) -> EffectiveEndpoint {
        EffectiveEndpoint {
            name: name.to_string(),
            base_url: base_url.to_string(),
            api_key: None,
            kind: kind.to_string(),
            headers: std::collections::HashMap::new(),
            source: "file",
        }
    }

    #[test]
    fn test_resolve_effective_endpoints_from_store() {
        let mut cfg = PersistedConfig::default();
        upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "ollama".to_string(),
                base_url: "http://127.0.0.1:11434".to_string(),
                api_key: None,
                kind: Some("local".to_string()),
                headers: None,
            },
        )
        .unwrap();
        upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "nim".to_string(),
                base_url: "https://integrate.api.nvidia.com/v1".to_string(),
                api_key: Some("nvapi-test".to_string()),
                kind: Some("custom".to_string()),
                headers: None,
            },
        )
        .unwrap();

        let eff = resolve_effective_config(&cfg, &CliConfigOverrides::default(), |_| None).unwrap();
        assert_eq!(eff.endpoints.len(), 2);
        let ollama = eff.endpoints.iter().find(|e| e.name == "ollama").unwrap();
        assert_eq!(ollama.base_url, "http://127.0.0.1:11434");
        assert_eq!(ollama.kind, "local");
        assert_eq!(ollama.source, "file");
        let nim = eff.endpoints.iter().find(|e| e.name == "nim").unwrap();
        assert_eq!(nim.api_key.as_deref(), Some("nvapi-test"));
    }

    #[test]
    fn test_env_overrides_named_endpoint_for_session() {
        let mut cfg = PersistedConfig::default();
        upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "local".to_string(),
                base_url: "http://file-url:11434".to_string(),
                api_key: None,
                kind: Some("local".to_string()),
                headers: None,
            },
        )
        .unwrap();

        let eff = resolve_effective_config(&cfg, &CliConfigOverrides::default(), |k| {
            if k == "HYPERCODE_LOCAL_URL" {
                Some("http://env-url:11434".to_string())
            } else {
                None
            }
        })
        .unwrap();

        let local = eff.endpoints.iter().find(|e| e.name == "local").unwrap();
        assert_eq!(local.base_url, "http://env-url:11434");
        assert_eq!(local.source, "env", "env override must be tagged");
        assert_eq!(eff.endpoints.len(), 1, "override replaces, not duplicates");
    }

    #[test]
    fn test_env_key_only_override_applies_to_existing_endpoint() {
        let mut cfg = PersistedConfig::default();
        upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "local".to_string(),
                base_url: "http://file-url:11434".to_string(),
                api_key: Some("file-key".to_string()),
                kind: Some("local".to_string()),
                headers: None,
            },
        )
        .unwrap();

        let eff = resolve_effective_config(&cfg, &CliConfigOverrides::default(), |k| {
            if k == "HYPERCODE_LOCAL_API_KEY" {
                Some("env-key".to_string())
            } else {
                None
            }
        })
        .unwrap();

        let local = eff.endpoints.iter().find(|e| e.name == "local").unwrap();
        assert_eq!(
            local.base_url, "http://file-url:11434",
            "URL stays from file"
        );
        assert_eq!(local.api_key.as_deref(), Some("env-key"));
        assert_eq!(eff.credentials.local_api_key.as_deref(), Some("env-key"));
    }

    #[test]
    fn test_pick_default_endpoint_priority() {
        let endpoints = vec![
            effective_endpoint("gateway", "https://gw", "gateway"),
            effective_endpoint("nim", "https://nim", "custom"),
            effective_endpoint("custom", "https://c", "custom"),
            effective_endpoint("ollama", "http://o", "local"),
        ];
        // Kind priority: local → gateway → custom, insertion order within.
        let picked = pick_default_endpoint(&endpoints, None).unwrap();
        assert_eq!(picked.name, "ollama");

        // Explicit default beats priority.
        let picked = pick_default_endpoint(&endpoints, Some("nim")).unwrap();
        assert_eq!(picked.name, "nim");

        // Case-insensitive explicit match.
        let picked = pick_default_endpoint(&endpoints, Some("NIM")).unwrap();
        assert_eq!(picked.name, "nim");

        // Unknown explicit falls back to priority.
        let picked = pick_default_endpoint(&endpoints, Some("missing")).unwrap();
        assert_eq!(picked.name, "ollama");

        // Without the local entry, gateway wins over custom.
        let endpoints: Vec<_> = endpoints
            .into_iter()
            .filter(|e| e.name != "ollama")
            .collect();
        let picked = pick_default_endpoint(&endpoints, None).unwrap();
        assert_eq!(picked.name, "gateway");
    }

    async fn start_mock_server(router: axum::Router) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        addr
    }

    #[tokio::test]
    async fn test_build_client_registers_named_endpoints() {
        use hyperinfer_core::{ChatMessage, ChatRequest};
        use std::sync::Arc as StdArc;

        let chat_json = || {
            axum::Json(serde_json::json!({
                "id": "chatcmpl-test",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "ok"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            }))
        };
        let hits = |_label: &'static str| {
            let counter = StdArc::new(std::sync::Mutex::new(0u32));
            let counter_clone = StdArc::clone(&counter);
            let app = axum::Router::new().route(
                "/v1/chat/completions",
                axum::routing::post(move |_headers: axum::http::HeaderMap| {
                    let counter = StdArc::clone(&counter_clone);
                    async move {
                        *counter.lock().unwrap() += 1;
                        chat_json()
                    }
                }),
            );
            (counter, app)
        };
        let (hits_a, app_a) = hits("a");
        let addr_a = start_mock_server(app_a).await;
        let (hits_b, app_b) = hits("b");
        let addr_b = start_mock_server(app_b).await;

        let mut eff = EffectiveRuntimeConfig {
            endpoints: vec![
                effective_endpoint("ollama", &format!("http://{addr_a}"), "local"),
                effective_endpoint("nvidia", &format!("http://{addr_b}"), "custom"),
            ],
            ..Default::default()
        };
        eff.model = Some("ollama/model-a".to_string());

        let (client, model) = build_client_from_effective(&eff).await.unwrap();
        assert_eq!(model, "ollama/model-a");

        // Both named providers are registered and routable by prefix.
        client
            .chat(
                "default",
                ChatRequest {
                    model: "nvidia/model-b".to_string(),
                    messages: vec![ChatMessage::user("hi")],
                    ..Default::default()
                },
            )
            .await
            .expect("chat via nvidia endpoint");
        assert_eq!(*hits_b.lock().unwrap(), 1, "nvidia mock must be hit");
        assert_eq!(*hits_a.lock().unwrap(), 0, "wrong endpoint hit");
    }

    #[tokio::test]
    async fn test_build_client_no_qwen_fallback_for_remote_defaults() {
        let eff = EffectiveRuntimeConfig {
            endpoints: vec![effective_endpoint("nvidia", "http://127.0.0.1:1", "custom")],
            ..Default::default()
        };

        let (_client, model) = build_client_from_effective(&eff).await.unwrap();
        assert_ne!(
            model, "qwen2.5-coder:latest",
            "remote defaults must not inject an Ollama-style fallback id"
        );
    }

    #[tokio::test]
    async fn test_endpoint_headers_reach_the_upstream_and_auth_survives() {
        use hyperinfer_core::{ChatMessage, ChatRequest};
        use std::sync::Arc as StdArc;

        let seen = StdArc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let seen_clone = StdArc::clone(&seen);
        let app = axum::Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move |headers: axum::http::HeaderMap| async move {
                let mut captured = seen_clone.lock().unwrap();
                for (name, value) in headers.iter() {
                    captured.push((name.to_string(), value.to_str().unwrap_or("").to_string()));
                }
                axum::Json(serde_json::json!({
                    "id": "chatcmpl-test",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "ok"},
                        "finish_reason": "stop"
                    }],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                }))
            }),
        );
        let addr = start_mock_server(app).await;

        let mut endpoint = effective_endpoint("opencode-go", &format!("http://{addr}"), "gateway");
        endpoint
            .headers
            .insert("x-opencode-session".to_string(), "ses_test123".to_string());
        endpoint.api_key = Some("oc_sk-test".to_string());
        let eff = EffectiveRuntimeConfig {
            endpoints: vec![endpoint],
            ..Default::default()
        };

        let (client, _model) = build_client_from_effective(&eff).await.unwrap();
        let request = ChatRequest {
            model: "glm-5.3".to_string(),
            messages: vec![ChatMessage::user("hi")],
            ..Default::default()
        };
        let response = client.chat("default", request).await;
        assert!(response.is_ok(), "chat failed: {:?}", response.err());

        let captured = seen.lock().unwrap();
        let get = |name: &str| {
            captured
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(
            get("x-opencode-session").as_deref(),
            Some("ses_test123"),
            "session header must reach the upstream: {:?}",
            *captured
        );
        assert_eq!(
            get("authorization").as_deref(),
            Some("Bearer oc_sk-test"),
            "auth header must not be clobbered: {:?}",
            *captured
        );
    }

    #[tokio::test]
    async fn test_endpoint_headers_reach_discovery() {
        use std::sync::Arc as StdArc;

        // The mock REQUIRES the session header: without it, 401 — with it,
        // a one-model catalog. This pins the whole discovery path.
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|headers: axum::http::HeaderMap| async move {
                if headers.get("x-opencode-session").is_none() {
                    return (
                        axum::http::StatusCode::UNAUTHORIZED,
                        axum::Json(serde_json::json!({"error": "MissingSessionID"})),
                    );
                }
                let session_ok = headers
                    .get("x-opencode-session")
                    .and_then(|v| v.to_str().ok())
                    .map(|v| v == "ses_test456")
                    .unwrap_or(false);
                let auth_ok = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(|v| v == "Bearer oc_sk-discovery")
                    .unwrap_or(false);
                if !(session_ok && auth_ok) {
                    return (
                        axum::http::StatusCode::UNAUTHORIZED,
                        axum::Json(serde_json::json!({"error": "bad header values"})),
                    );
                }
                (
                    axum::http::StatusCode::OK,
                    axum::Json(serde_json::json!({ "data": [{ "id": "glm-5.3" }] })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let _ = StdArc::new(()); // keep StdArc import used if later needed

        let mut headers = std::collections::HashMap::new();
        headers.insert("x-opencode-session".to_string(), "ses_test456".to_string());
        let eff = EffectiveRuntimeConfig {
            endpoints: vec![EffectiveEndpoint {
                name: "opencode-go".to_string(),
                base_url: format!("http://{addr}"),
                api_key: Some("oc_sk-discovery".to_string()),
                kind: "gateway".to_string(),
                headers,
                source: "file",
            }],
            ..Default::default()
        };

        // The `discover_models_from_config` path (models listing).
        let models = crate::models::discover_models_from_config(&eff)
            .await
            .unwrap();
        assert!(
            models.iter().any(|m| m.id == "glm-5.3"),
            "session header must reach discovery: {models:?}"
        );

        // The default-model auto-detection path (build_client probes the
        // default endpoint).
        let (_client, model) = build_client_from_effective(&eff).await.unwrap();
        assert_eq!(
            model, "glm-5.3",
            "auto-detection must succeed through headers"
        );
    }

    #[test]
    fn test_redacted_view_lists_endpoints_with_masked_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(tmp.path().to_path_buf());
        let mut cfg = PersistedConfig::default();
        upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "nim".to_string(),
                base_url: "https://integrate.api.nvidia.com/v1".to_string(),
                api_key: Some("nvapi-verylongsecret".to_string()),
                kind: Some("custom".to_string()),
                headers: None,
            },
        )
        .unwrap();
        upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "ollama".to_string(),
                base_url: "http://127.0.0.1:11434".to_string(),
                api_key: None,
                kind: Some("local".to_string()),
                headers: None,
            },
        )
        .unwrap();
        upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "local".to_string(),
                base_url: "http://127.0.0.1:11435".to_string(),
                api_key: Some("legacy-slot-key-abcdef".to_string()),
                kind: Some("local".to_string()),
                headers: None,
            },
        )
        .unwrap();
        store.save(&cfg).unwrap();

        let view = store
            .redacted_view_with_env(|_| None)
            .expect("redacted view");

        let nim = view
            .endpoints
            .iter()
            .find(|e| e.name == "nim")
            .expect("nim endpoint status");
        assert!(nim.api_key_configured);
        assert_eq!(
            nim.masked_key.as_deref(),
            Some(mask_secret("nvapi-verylongsecret").as_str())
        );
        assert!(!nim
            .masked_key
            .as_deref()
            .unwrap()
            .contains("verylongsecret"));

        let ollama = view
            .endpoints
            .iter()
            .find(|e| e.name == "ollama")
            .expect("ollama endpoint status");
        assert!(!ollama.api_key_configured);
        assert_eq!(ollama.masked_key, None);

        // The legacy provider statuses derive from the endpoint records.
        assert!(
            view.providers.local.configured,
            "local slot derives from the 'local' endpoint when present"
        );
    }

    #[tokio::test]
    async fn test_discovery_labels_models_with_endpoint_names() {
        use crate::models::discover_models_from_config;

        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({ "data": [{ "id": "model-a" }] }))
            }),
        );
        let addr_a = start_mock_server(app).await;
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({ "data": [{ "id": "model-b" }] }))
            }),
        );
        let addr_b = start_mock_server(app).await;

        let eff = EffectiveRuntimeConfig {
            endpoints: vec![
                effective_endpoint("ollama", &format!("http://{addr_a}"), "local"),
                effective_endpoint("nim", &format!("http://{addr_b}"), "custom"),
            ],
            ..Default::default()
        };

        let models = discover_models_from_config(&eff).await.unwrap();
        assert!(
            models
                .iter()
                .any(|m| m.id == "model-a" && m.provider == "ollama"),
            "{models:?}"
        );
        assert!(
            models
                .iter()
                .any(|m| m.id == "model-b" && m.provider == "nim"),
            "{models:?}"
        );
    }

    #[test]
    fn memory_settings_defaults_and_roundtrip() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ConfigStore::new(dir.path().to_path_buf());
        let cfg = store.load().unwrap();
        assert!(cfg.settings.memory.enabled);
        assert!(cfg.settings.memory.write_approval);
        assert_eq!(cfg.settings.memory.tier0_token_cap, 800);
        assert_eq!(cfg.settings.memory.remote_scopes, "repo,team");
    }

    #[test]
    fn partial_memory_table_deserializes_with_defaults() {
        let settings: HyperCodeSettings =
            toml::from_str("[memory]\nembedding_model = \"text-embedding-3-small\"\n").unwrap();
        assert_eq!(
            settings.memory.embedding_model.as_deref(),
            Some("text-embedding-3-small")
        );
        assert!(settings.memory.enabled);
        assert!(settings.memory.write_approval);
        assert_eq!(settings.memory.tier0_token_cap, 800);
        assert_eq!(settings.memory.remote_scopes, "repo,team");
    }

    #[test]
    fn memory_keys_set_and_unset() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ConfigStore::new(dir.path().to_path_buf());
        store.set_key("memory.write_approval", "false").unwrap();
        store.set_key("memory.tier0_token_cap", "1200").unwrap();
        store
            .set_key("memory.embedding_model", "text-embedding-3-small")
            .unwrap();
        let cfg = store.load().unwrap();
        assert!(!cfg.settings.memory.write_approval);
        assert_eq!(cfg.settings.memory.tier0_token_cap, 1200);
        assert_eq!(
            cfg.settings.memory.embedding_model.as_deref(),
            Some("text-embedding-3-small")
        );

        store.unset_key("memory.embedding_model").unwrap();
        store.unset_key("memory.write_approval").unwrap();
        let cfg = store.load().unwrap();
        assert_eq!(cfg.settings.memory.embedding_model, None);
        assert!(cfg.settings.memory.write_approval);
    }

    #[test]
    fn invalid_memory_values_are_rejected() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ConfigStore::new(dir.path().to_path_buf());
        assert!(store.set_key("memory.enabled", "maybe").is_err());
        assert!(store.set_key("memory.tier0_token_cap", "lots").is_err());
    }

    #[test]
    fn compaction_partial_toml_and_set_unset() {
        let settings: HyperCodeSettings = toml::from_str(
            r#"
            [compaction]
            compaction_ratio = 0.90
            "#,
        )
        .unwrap();
        assert_eq!(settings.compaction.compaction_ratio, 0.90);
        assert_eq!(settings.compaction.keep_recent_messages, 16);
        assert_eq!(settings.compaction.max_old_tool_output_chars, 2_400);
        assert!(settings.compaction.auto_model_budget);

        let dir = tempfile::TempDir::new().unwrap();
        let store = ConfigStore::new(dir.path().to_path_buf());
        store.set_key("compaction.ratio", "0.80").unwrap();
        store
            .set_key("compaction.keep_recent_messages", "24")
            .unwrap();
        assert!(store.set_key("compaction.ratio", "1.5").is_err());

        let cfg = store.load().unwrap();
        assert_eq!(cfg.settings.compaction.compaction_ratio, 0.80);
        assert_eq!(cfg.settings.compaction.keep_recent_messages, 24);

        store.unset_key("compaction.ratio").unwrap();
        let cfg = store.load().unwrap();
        assert_eq!(cfg.settings.compaction.compaction_ratio, 0.85);
    }

    #[test]
    fn effort_set_unset_and_effective_precedence() {
        use hyperinfer_core::ReasoningEffort;
        let dir = tempfile::TempDir::new().unwrap();
        let store = ConfigStore::new(dir.path().to_path_buf());
        store.set_key("effort", "high").unwrap();
        assert_eq!(
            store.load().unwrap().settings.effort,
            Some(ReasoningEffort::High)
        );
        assert!(store.set_key("effort", "bogus").is_err());
        store.unset_key("effort").unwrap();
        assert_eq!(store.load().unwrap().settings.effort, None);

        let mut persisted = PersistedConfig::default();
        persisted.settings.effort = Some(ReasoningEffort::Low);
        let env = |k: &str| (k == "HYPERCODE_EFFORT").then(|| "medium".to_string());
        let eff =
            resolve_effective_config(&persisted, &CliConfigOverrides::default(), env).unwrap();
        assert_eq!(
            eff.effort,
            Some(ReasoningEffort::Medium),
            "env beats persisted"
        );
        let cli = CliConfigOverrides {
            effort: Some(ReasoningEffort::Max),
            ..Default::default()
        };
        let eff = resolve_effective_config(&persisted, &cli, env).unwrap();
        assert_eq!(eff.effort, Some(ReasoningEffort::Max), "cli beats env");
        let eff =
            resolve_effective_config(&persisted, &CliConfigOverrides::default(), |_| None).unwrap();
        assert_eq!(eff.effort, Some(ReasoningEffort::Low), "persisted fallback");
    }
}
