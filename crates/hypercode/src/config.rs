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

/// User-facing settings (non-secret).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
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
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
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
            "openai_api_key" => cfg.credentials.openai_api_key = Some(value.to_string()),
            "anthropic_api_key" => cfg.credentials.anthropic_api_key = Some(value.to_string()),
            "gemini_api_key" => cfg.credentials.gemini_api_key = Some(value.to_string()),
            "antigravity_api_key" => {
                cfg.credentials.antigravity_api_key = Some(value.to_string());
            }
            "local_api_key" => upsert_slot_key(&mut cfg, "local", value)?,
            "gateway_api_key" => upsert_slot_key(&mut cfg, "gateway", value)?,
            "custom_api_key" => upsert_slot_key(&mut cfg, "custom", value)?,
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
            "openai_api_key" => cfg.credentials.openai_api_key = None,
            "anthropic_api_key" => cfg.credentials.anthropic_api_key = None,
            "gemini_api_key" => cfg.credentials.gemini_api_key = None,
            "antigravity_api_key" => cfg.credentials.antigravity_api_key = None,
            "local_api_key" => clear_slot_key(&mut cfg, "local"),
            "gateway_api_key" => clear_slot_key(&mut cfg, "gateway"),
            "custom_api_key" => clear_slot_key(&mut cfg, "custom"),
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
        let local_url =
            non_empty_env("HYPERCODE_LOCAL_URL").unwrap_or_else(|| cfg.settings.local_url.clone());
        let gateway_url = non_empty_env("HYPERCODE_GATEWAY_URL")
            .unwrap_or_else(|| cfg.settings.gateway_url.clone());
        let custom_base_url =
            non_empty_env("HYPERCODE_CUSTOM_BASE_URL").or(cfg.settings.custom_base_url.clone());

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
                &cfg.credentials.local_api_key,
                non_empty_env("HYPERCODE_LOCAL_API_KEY"),
            ),
            gateway: self.provider_status(
                "gateway",
                &cfg.credentials.gateway_api_key,
                non_empty_env("HYPERCODE_GATEWAY_API_KEY"),
            ),
            custom: self.provider_status(
                "custom",
                &cfg.credentials.custom_api_key,
                non_empty_env("HYPERCODE_CUSTOM_API_KEY"),
            ),
        };

        Ok(RedactedConfigView {
            default_model,
            editor_model,
            compaction_model,
            approval_mode,
            local_url,
            gateway_url,
            custom_base_url,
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
}

/// Effective runtime configuration after resolving all sources.
#[derive(Debug, Clone)]
pub struct EffectiveRuntimeConfig {
    pub model: Option<String>,
    pub editor_model: Option<String>,
    pub compaction_model: Option<String>,
    pub approval_mode: ApprovalMode,
    pub local_url: Option<String>,
    pub gateway_url: Option<String>,
    pub custom_base_url: Option<String>,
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

    // URLs: CLI > Env > Persisted. Transitional bridge of the provider-based
    // migration: the legacy slots now live as named endpoint records, so the
    // endpoint store is the final fallback for each slot's URL and key —
    // every legacy consumer keeps working unchanged until Task 5 rewires
    // them onto `endpoints` directly.
    let endpoint_url = |name: &str| -> Option<String> {
        persisted
            .settings
            .endpoints
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .map(|e| e.base_url.trim().to_string())
            .filter(|u| !u.is_empty())
    };
    let endpoint_key = |name: &str| -> Option<String> {
        persisted
            .settings
            .endpoints
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .and_then(|e| e.api_key.clone())
    };

    let local_url = cli
        .local_url
        .clone()
        .or_else(|| non_empty_env("HYPERCODE_LOCAL_URL"))
        .or_else(|| {
            if persisted.settings.local_url.is_empty() {
                None
            } else {
                Some(persisted.settings.local_url.clone())
            }
        })
        .or_else(|| endpoint_url("local"))
        .map(|url| validate_endpoint_url(&url))
        .transpose()?;

    let gateway_url = non_empty_env("HYPERCODE_GATEWAY_URL")
        .or_else(|| {
            if persisted.settings.gateway_url.is_empty() {
                None
            } else {
                Some(persisted.settings.gateway_url.clone())
            }
        })
        .or_else(|| endpoint_url("gateway"))
        .map(|url| validate_endpoint_url(&url))
        .transpose()?;

    let custom_base_url = non_empty_env("HYPERCODE_CUSTOM_BASE_URL")
        .or(persisted.settings.custom_base_url.clone())
        .or_else(|| endpoint_url("custom"))
        .map(|url| validate_endpoint_url(&url))
        .transpose()?;

    // Credentials: Env > Persisted (legacy fields, then endpoint records)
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
        local_url,
        gateway_url,
        custom_base_url,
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

    // Determine OpenAI-compatible endpoint
    let mut detected_model: Option<String> = None;
    let mut default_provider: Option<Provider> = None;
    let mut endpoint_url: Option<String> = None;
    let mut endpoint_key: Option<String> = None;
    let mut endpoint_label: Option<String> = None;

    if let Some(url) = &eff.local_url {
        endpoint_url = Some(url.clone());
        endpoint_key = eff
            .credentials
            .local_api_key
            .clone()
            .or(Some("local".to_string()));
        endpoint_label = Some("local".to_string());
    } else if let Some(url) = &eff.gateway_url {
        endpoint_url = Some(url.clone());
        endpoint_key = eff
            .credentials
            .gateway_api_key
            .clone()
            .or(Some("gateway".to_string()));
        endpoint_label = Some("gateway".to_string());
    } else if let Some(url) = &eff.custom_base_url {
        endpoint_url = Some(url.clone());
        endpoint_key = eff
            .credentials
            .custom_api_key
            .clone()
            .or(Some("custom".to_string()));
        endpoint_label = Some("custom".to_string());
    }

    if let Some(ref url) = endpoint_url {
        api_keys.insert(
            "other".to_string(),
            endpoint_key.clone().unwrap_or_default(),
        );
        default_provider = Some(Provider::Other);

        // Auto-discover model if not explicitly set
        if eff.model.is_none() {
            let label = endpoint_label.as_deref().unwrap_or("local");
            let key = endpoint_key.as_deref();
            let timeout = std::time::Duration::from_secs(3);
            match crate::models::discover_endpoint_models(url, key, label, timeout).await {
                Ok(models) if !models.is_empty() => {
                    detected_model = Some(models[0].id.clone());
                }
                _ => {
                    detected_model = Some("qwen2.5-coder:latest".to_string());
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
             ANTIGRAVITY_API_KEY environment variables, or use --local-url with a local model \
             server, or run 'hypercode config set' to configure credentials."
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

    // Register OpenAI-compatible provider if endpoint is configured
    if let Some(url) = endpoint_url {
        let normalized = normalize_endpoint_url(&url);
        let provider = OpenAiProvider::with_name_and_base_url("other", &normalized)
            .map_err(|e| format!("Failed to create OpenAI provider for {}: {}", url, e))?;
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
            local_url: Some(url),
            gateway_url: None,
            custom_base_url: None,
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
}
