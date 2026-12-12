//! `hypercode providers` — connect HyperCode to preconfigured providers
//! (local runtimes, hosted API keys, plan gateways) from the shared preset
//! catalog, with append-only persistence into the `[[endpoints]]` store.

use crate::config::{ConfigStore, EndpointConfig, PersistedConfig};
use hyperinfer_core::{builtin_provider_presets, find_provider_preset, ProviderPreset};

/// CLI/TUI verbs for the providers command.
#[derive(Debug, Clone, PartialEq)]
pub enum ProvidersCommand {
    /// List presets + configured status (default verb).
    List,
    /// Connect a preset (or a custom OpenAI-compatible endpoint).
    Add {
        preset: Option<String>,
        name: Option<String>,
        url: Option<String>,
        key: Option<String>,
        no_probe: bool,
    },
    /// Set the default endpoint for bare model ids.
    Use { name: String },
    /// Remove an endpoint record or unset a cloud credential.
    Remove { name: String },
}

/// The cloud provider ids whose keys live in credentials.toml (not the
/// endpoint store) — `add`/`remove` translate for them.
const CLOUD_PRESET_IDS: &[&str] = &["openai", "anthropic", "gemini"];

fn endpoint_of(cfg: &PersistedConfig, name: &str) -> Option<EndpointConfig> {
    cfg.settings
        .endpoints
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(name))
        .cloned()
}

fn format_list(cfg: &PersistedConfig) -> String {
    let mut out = String::new();
    out.push_str("Providers:\n");
    if cfg.settings.endpoints.is_empty() {
        out.push_str("  (no endpoints configured)\n");
    }
    for ep in &cfg.settings.endpoints {
        let is_default = cfg
            .settings
            .default_endpoint
            .as_deref()
            .map(|d| d.eq_ignore_ascii_case(&ep.name))
            .unwrap_or(false);
        let key_marker = if ep
            .api_key
            .as_deref()
            .map(|k| !k.trim().is_empty())
            .unwrap_or(false)
        {
            "✔"
        } else {
            "—"
        };
        let default_marker = if is_default { " ★" } else { "" };
        out.push_str(&format!(
            "  {} [{}] {} key:{}{}\n",
            ep.name,
            ep.kind.as_deref().unwrap_or("custom"),
            ep.base_url,
            key_marker,
            default_marker
        ));
    }
    out.push_str("\nCloud credentials (api keys):\n");
    let cloud = [
        ("openai", &cfg.credentials.openai_api_key),
        ("anthropic", &cfg.credentials.anthropic_api_key),
        ("gemini", &cfg.credentials.gemini_api_key),
        ("antigravity", &cfg.credentials.antigravity_api_key),
    ];
    for (name, key) in cloud {
        let marker = if key.is_some() { "configured" } else { "—" };
        out.push_str(&format!("  {name}: {marker}\n"));
    }
    out.push_str("\nPresets (hypercode providers add <preset>):\n");
    for preset in builtin_provider_presets() {
        let enabled = if preset.enabled { "" } else { " (disabled)" };
        let key_note = preset
            .key_hint
            .as_deref()
            .map(|h| format!(" — key: {h}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "  {} — {}{}{}\n",
            preset.id, preset.notes, key_note, enabled
        ));
    }
    out
}

async fn probe_endpoint(
    url: &str,
    key: Option<&str>,
    name: &str,
    headers: &std::collections::HashMap<String, String>,
) -> Result<usize, String> {
    let timeout = std::time::Duration::from_secs(5);
    let extra: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    crate::models::discover_endpoint_models_with_headers(url, key, name, timeout, &extra)
        .await
        .map(|models| models.len())
}

async fn probe_cloud(preset_id: &str, key: &str) -> Result<usize, String> {
    let registry = hyperinfer_providers::ProviderRegistry::new();
    hyperinfer_providers::init_default_registry(&registry);
    let provider = registry
        .get(preset_id)
        .ok_or_else(|| format!("no {preset_id} provider in registry"))?;
    provider
        .list_models(key)
        .await
        .map(|models| models.len())
        .map_err(|e| e.to_string())
}

fn preset_line(preset: &ProviderPreset) -> String {
    let key_hint = preset
        .key_hint
        .as_deref()
        .map(|h| format!(" Key: {h}."))
        .unwrap_or_default();
    format!("{} — {}{}", preset.id, preset.notes, key_hint)
}

/// Execute a providers command; returns user-facing output. Saves always
/// win (login-command precedent): a failed probe is reported, not fatal.
pub async fn run_providers_command(cmd: ProvidersCommand) -> Result<String, String> {
    let store = ConfigStore::default_location()?;
    run_providers_command_with_store(&store, cmd).await
}

/// Store-parameterized core (tests pass tempdir stores; the CLI uses the
/// default location).
pub async fn run_providers_command_with_store(
    store: &ConfigStore,
    cmd: ProvidersCommand,
) -> Result<String, String> {
    match cmd {
        ProvidersCommand::List => {
            let cfg = store.load()?;
            let mut out = format_list(&cfg);
            // Configuration visibility sync: when a gateway endpoint is
            // configured, show the gateway's secret-free provider pool.
            // Best-effort — a dead gateway never fails the listing.
            if let Some(gateway) = cfg
                .settings
                .endpoints
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case("gateway"))
            {
                out.push_str(&format!("\nVia gateway ({}):\n", gateway.base_url));
                match crate::gateway::GatewayClient::new(&gateway.base_url, gateway.api_key.clone())
                {
                    Ok(client) => match client.fetch_providers().await {
                        Ok(providers) => {
                            let active: Vec<_> = providers.iter().filter(|p| p.is_active).collect();
                            if active.is_empty() {
                                out.push_str("  (none configured on gateway)\n");
                            }
                            for provider in active {
                                let key_marker = if provider.api_key_configured {
                                    "✔"
                                } else {
                                    "—"
                                };
                                out.push_str(&format!(
                                    "  {} [{}] preset:{} key:{}\n",
                                    provider.name,
                                    provider.kind,
                                    provider.preset_id.as_deref().unwrap_or("-"),
                                    key_marker
                                ));
                            }
                        }
                        Err(e) => {
                            out.push_str(&format!("  unavailable ({e})\n"));
                        }
                    },
                    Err(e) => {
                        out.push_str(&format!("  unavailable ({e})\n"));
                    }
                }
            }
            Ok(out)
        }
        ProvidersCommand::Add {
            preset,
            name,
            url,
            key,
            no_probe,
        } => {
            let Some(preset_id) = preset else {
                // Bare `add` with no preset: interactive picker on TTY,
                // else the catalog listing.
                if crate::tui::is_interactive_tty() {
                    return interactive_add(store).await;
                }
                let cfg = store.load()?;
                return Ok(format_list(&cfg));
            };
            let Some(preset) = find_provider_preset(&preset_id) else {
                let ids: Vec<String> = builtin_provider_presets()
                    .into_iter()
                    .map(|p| p.id)
                    .collect();
                return Err(format!(
                    "Unknown preset '{}'. Available: {}",
                    preset_id,
                    ids.join(", ")
                ));
            };
            if !preset.enabled {
                return Err(format!(
                    "Preset '{}' is currently disabled — {}",
                    preset.id, preset.notes
                ));
            }

            // Cloud presets write credential keys, not endpoint records.
            if CLOUD_PRESET_IDS.contains(&preset.id.as_str()) {
                let Some(key) = key.clone() else {
                    return Err(format!(
                        "Preset '{}' requires an API key — pass --key ({}).",
                        preset.id,
                        preset
                            .key_hint
                            .as_deref()
                            .unwrap_or("from your provider console")
                    ));
                };
                store.set_key(&format!("{}_api_key", preset.id), &key)?;
                let mut out = format!(
                    "{} stored in credentials (cloud provider {}).\n",
                    key_masked(&key),
                    preset.id
                );
                if no_probe {
                    return Ok(out);
                }
                match probe_cloud(&preset.id, &key).await {
                    Ok(count) => out.push_str(&format!("Probe: {count} models reachable.\n")),
                    Err(e) => out.push_str(&format!("Saved, but probe failed: {e}\n")),
                }
                return Ok(out);
            }

            // Endpoint presets.
            let endpoint_name = name.clone().unwrap_or_else(|| preset.id.clone());
            let base_url = match url.clone() {
                Some(u) => crate::config::validate_endpoint_url(&u)?,
                None => {
                    if preset.default_base_url.is_empty() {
                        return Err(format!(
                            "Preset '{}' requires --url (any OpenAI-compatible endpoint).",
                            preset.id
                        ));
                    }
                    preset.default_base_url.clone()
                }
            };
            let mut record = EndpointConfig {
                name: endpoint_name.clone(),
                base_url: base_url.clone(),
                api_key: key.clone().filter(|k| !k.trim().is_empty()),
                kind: Some(preset_kind_string(&preset)),
                headers: None,
            };
            // OpenCode Go requires a stable per-client session header.
            if preset.requires_session_header {
                let mut headers = record.headers.clone().unwrap_or_default();
                headers
                    .entry("x-opencode-session".to_string())
                    .or_insert_with(|| format!("ses_{}", uuid::Uuid::new_v4().simple()));
                record.headers = Some(headers);
            }
            let mut cfg = store.load()?;
            crate::config::upsert_endpoint(&mut cfg, record)?;
            store.save(&cfg)?;

            let mut out = format!("Endpoint '{}' saved: {base_url}\n", endpoint_name);
            if no_probe {
                return Ok(out);
            }
            let stored = cfg
                .settings
                .endpoints
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(&endpoint_name))
                .cloned();
            let (stored_key, stored_headers) = match &stored {
                Some(ep) => (ep.api_key.clone(), ep.headers.clone().unwrap_or_default()),
                None => (None, std::collections::HashMap::new()),
            };
            match probe_endpoint(
                &base_url,
                stored_key.as_deref(),
                &endpoint_name,
                &stored_headers,
            )
            .await
            {
                Ok(count) => out.push_str(&format!("Probe: {count} models reachable.\n")),
                Err(e) => out.push_str(&format!("Saved, but probe failed: {e}\n")),
            }
            Ok(out)
        }
        ProvidersCommand::Use { name } => {
            let cfg = store.load()?;
            if endpoint_of(&cfg, &name).is_some() {
                store.set_key("default_endpoint", &name)?;
                Ok(format!("Default endpoint set to '{name}'."))
            } else if CLOUD_PRESET_IDS.contains(&name.to_ascii_lowercase().as_str()) {
                Ok(
                    "Cloud providers are always available once keyed — pick a model with \
                     --model <id> or /model instead."
                        .to_string(),
                )
            } else {
                let names: Vec<String> = cfg
                    .settings
                    .endpoints
                    .iter()
                    .map(|e| e.name.clone())
                    .collect();
                Err(format!(
                    "No endpoint named '{}'. Configured: {}",
                    name,
                    if names.is_empty() {
                        "(none)".to_string()
                    } else {
                        names.join(", ")
                    }
                ))
            }
        }
        ProvidersCommand::Remove { name } => {
            let mut cfg = store.load()?;
            if crate::config::remove_endpoint(&mut cfg, &name)? {
                store.save(&cfg)?;
                Ok(format!(
                    "Endpoint '{}' removed from config.toml (endpoints).",
                    name
                ))
            } else if CLOUD_PRESET_IDS.contains(&name.to_ascii_lowercase().as_str()) {
                store.unset_key(&format!("{}_api_key", name.to_ascii_lowercase()))?;
                Ok(format!(
                    "Cloud credential '{}' removed from credentials.toml.",
                    name.to_ascii_lowercase()
                ))
            } else {
                Err(format!(
                    "Nothing to remove: no endpoint or cloud credential named '{}'.",
                    name
                ))
            }
        }
    }
}

fn preset_kind_string(preset: &ProviderPreset) -> String {
    match preset.kind {
        hyperinfer_core::PresetKind::Local => "local".to_string(),
        hyperinfer_core::PresetKind::Gateway => "gateway".to_string(),
        hyperinfer_core::PresetKind::Custom => "custom".to_string(),
    }
}

fn key_masked(key: &str) -> String {
    let mask = crate::config::mask_secret(key);
    if mask.is_empty() {
        "[redacted]".to_string()
    } else {
        mask
    }
}

async fn interactive_add(store: &ConfigStore) -> Result<String, String> {
    let presets = builtin_provider_presets();
    println!("Add a provider — pick a preset:");
    for (i, preset) in presets.iter().enumerate() {
        let disabled = if preset.enabled { "" } else { " (disabled)" };
        println!("  {:2}. {}", i + 1, preset_line(preset));
        let _ = disabled;
    }
    print!("Preset id or number: ");
    use std::io::Write;
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("failed to read selection: {e}"))?;
    let choice = line.trim();
    if choice.is_empty() {
        return Ok("Cancelled.".to_string());
    }
    let preset_id = match choice.parse::<usize>() {
        Ok(n) if n >= 1 && n <= presets.len() => presets[n - 1].id.clone(),
        _ => choice.to_string(),
    };
    let preset =
        find_provider_preset(&preset_id).ok_or_else(|| format!("Unknown preset '{preset_id}'."))?;

    // Gather key/url per preset requirements.
    let mut key = None;
    if preset.api_key_required {
        print!("API key{}: ", {
            if let Some(hint) = preset.key_hint.as_deref() {
                format!(" ({hint})")
            } else {
                String::new()
            }
        });
        std::io::stdout().flush().ok();
        let mut kline = String::new();
        std::io::stdin()
            .read_line(&mut kline)
            .map_err(|e| format!("failed to read key: {e}"))?;
        let k = kline.trim().to_string();
        if k.is_empty() {
            return Err(format!("Preset '{}' requires an API key.", preset.id));
        }
        key = Some(k);
    }
    let url = if preset.default_base_url.is_empty() {
        print!("Base URL: ");
        std::io::stdout().flush().ok();
        let mut uline = String::new();
        std::io::stdin()
            .read_line(&mut uline)
            .map_err(|e| format!("failed to read URL: {e}"))?;
        let u = uline.trim().to_string();
        if u.is_empty() {
            return Err("Base URL is required for this preset.".to_string());
        }
        Some(u)
    } else {
        None
    };

    // Reuse the scripted Add flow (boxed to satisfy async recursion rules).
    Box::pin(run_providers_command_with_store(
        store,
        ProvidersCommand::Add {
            preset: Some(preset.id),
            name: None,
            url,
            key,
            no_probe: false,
        },
    ))
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, ConfigStore) {
        let tmp = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(tmp.path().to_path_buf());
        (tmp, store)
    }

    #[test]
    fn test_parse_providers_command() {
        use crate::cli::CliOptions;
        let opts = CliOptions::parse_from(["providers"]).unwrap();
        assert_eq!(opts.providers_command, Some(ProvidersCommand::List));

        let opts = CliOptions::parse_from(["providers", "list"]).unwrap();
        assert_eq!(opts.providers_command, Some(ProvidersCommand::List));

        let opts = CliOptions::parse_from(["providers", "add", "ollama"]).unwrap();
        assert!(matches!(
            opts.providers_command,
            Some(ProvidersCommand::Add { preset: Some(ref p), .. }) if p == "ollama"
        ));

        let opts =
            CliOptions::parse_from(["providers", "add", "nim", "--key", "nvapi-x", "--no-probe"])
                .unwrap();
        assert!(matches!(
            opts.providers_command,
            Some(ProvidersCommand::Add {
                preset: Some(ref p),
                key: Some(ref k),
                no_probe: true,
                ..
            }) if p == "nim" && k == "nvapi-x"
        ));

        let opts = CliOptions::parse_from(["providers", "use", "ollama"]).unwrap();
        assert!(matches!(
            opts.providers_command,
            Some(ProvidersCommand::Use { ref name }) if name == "ollama"
        ));

        let opts = CliOptions::parse_from(["providers", "remove", "ollama"]).unwrap();
        assert!(matches!(
            opts.providers_command,
            Some(ProvidersCommand::Remove { ref name }) if name == "ollama"
        ));

        assert!(CliOptions::parse_from(["providers", "wat"]).is_err());
        // `providers add` with no preset is the interactive picker — valid.
        assert!(CliOptions::parse_from(["providers", "add"]).is_ok());
        assert!(CliOptions::parse_from(["providers", "add", "ollama", "--wat"]).is_err());
    }

    #[tokio::test]
    async fn test_add_ollama_saves_even_when_probe_fails() {
        let (_tmp, store) = temp_store();

        let out = run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("ollama".to_string()),
                name: None,
                url: Some("http://127.0.0.1:9".to_string()),
                key: None,
                no_probe: false,
            },
        )
        .await
        .expect("add must not fail on probe errors");

        assert!(out.contains("saved"), "{out}");
        assert!(
            out.contains("probe failed"),
            "probe failure must be reported: {out}"
        );

        let cfg = store.load().unwrap();
        let ollama = cfg
            .settings
            .endpoints
            .iter()
            .find(|e| e.name == "ollama")
            .expect("endpoint persisted");
        assert_eq!(ollama.base_url, "http://127.0.0.1:9");
        assert_eq!(ollama.kind.as_deref(), Some("local"));
    }

    #[tokio::test]
    async fn test_add_ollama_probes_and_reports_models() {
        let (_tmp, store) = temp_store();

        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({ "data": [{ "id": "llama3" }] }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let out = run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("ollama".to_string()),
                name: None,
                url: Some(format!("http://{addr}")),
                key: None,
                no_probe: false,
            },
        )
        .await
        .unwrap();
        assert!(out.contains("1 models"), "{out}");
    }

    #[tokio::test]
    async fn test_add_opencode_go_writes_session_header() {
        let (_tmp, store) = temp_store();

        let out = run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("opencode-go".to_string()),
                name: None,
                url: None,
                key: Some("oc_sk-test".to_string()),
                no_probe: true,
            },
        )
        .await
        .unwrap();
        assert!(out.contains("saved"), "{out}");

        let cfg = store.load().unwrap();
        let go = cfg
            .settings
            .endpoints
            .iter()
            .find(|e| e.name == "opencode-go")
            .expect("opencode-go endpoint");
        let headers = go.headers.as_ref().expect("session headers present");
        let session = headers.get("x-opencode-session").expect("session id");
        assert!(session.starts_with("ses_"), "uuid v4 simple: {session}");
        assert_eq!(go.kind.as_deref(), Some("gateway"));
    }

    #[tokio::test]
    async fn test_readd_keeps_stored_key_field_merge() {
        let (_tmp, store) = temp_store();

        run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("ollama".to_string()),
                name: None,
                url: Some("http://127.0.0.1:9".to_string()),
                key: Some("treasured-key".to_string()),
                no_probe: true,
            },
        )
        .await
        .unwrap();

        // Re-add with only a new URL — the key must survive.
        run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("ollama".to_string()),
                name: None,
                url: Some("http://127.0.0.1:10".to_string()),
                key: None,
                no_probe: true,
            },
        )
        .await
        .unwrap();

        let cfg = store.load().unwrap();
        assert_eq!(cfg.settings.endpoints.len(), 1);
        let ollama = &cfg.settings.endpoints[0];
        assert_eq!(ollama.base_url, "http://127.0.0.1:10");
        assert_eq!(ollama.api_key.as_deref(), Some("treasured-key"));
    }

    #[tokio::test]
    async fn test_add_cloud_preset_writes_credential_not_endpoint() {
        let (_tmp, store) = temp_store();

        // Keyless cloud add fails with guidance.
        let err = run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("openai".to_string()),
                name: None,
                url: None,
                key: None,
                no_probe: true,
            },
        )
        .await
        .expect_err("cloud preset requires a key");
        assert!(err.contains("requires an API key"), "{err}");

        let out = run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("openai".to_string()),
                name: None,
                url: None,
                key: Some("sk-cloud-secret".to_string()),
                no_probe: true,
            },
        )
        .await
        .unwrap();
        assert!(out.contains("stored in credentials"), "{out}");
        assert!(
            !out.contains("sk-cloud-secret"),
            "raw key must not be printed: {out}"
        );

        let cfg = store.load().unwrap();
        assert_eq!(
            cfg.credentials.openai_api_key.as_deref(),
            Some("sk-cloud-secret")
        );
        assert!(
            cfg.settings.endpoints.is_empty(),
            "cloud keys must not create endpoint records"
        );
    }

    #[tokio::test]
    async fn test_add_reserved_name_rejected() {
        let (_tmp, store) = temp_store();

        let err = run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("openai-compatible".to_string()),
                name: Some("OpenAI".to_string()),
                url: Some("http://x:1234".to_string()),
                key: None,
                no_probe: true,
            },
        )
        .await
        .expect_err("reserved name must be rejected");
        assert!(err.contains("reserved"), "{err}");
    }

    #[tokio::test]
    async fn test_add_unknown_and_disabled_presets() {
        let (_tmp, store) = temp_store();

        let err = run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("nope".to_string()),
                name: None,
                url: None,
                key: None,
                no_probe: true,
            },
        )
        .await
        .expect_err("unknown preset");
        assert!(err.contains("Available"), "{err}");
    }

    #[tokio::test]
    async fn test_use_and_remove_semantics() {
        let (_tmp, store) = temp_store();

        run_providers_command_with_store(
            &store,
            ProvidersCommand::Add {
                preset: Some("ollama".to_string()),
                name: None,
                url: Some("http://127.0.0.1:9".to_string()),
                key: None,
                no_probe: true,
            },
        )
        .await
        .unwrap();

        let out = run_providers_command_with_store(
            &store,
            ProvidersCommand::Use {
                name: "OLLAMA".to_string(),
            },
        )
        .await
        .unwrap();
        assert!(out.contains("Default endpoint set"), "{out}");

        // Cloud id on `use`: guidance, not error.
        let out = run_providers_command_with_store(
            &store,
            ProvidersCommand::Use {
                name: "openai".to_string(),
            },
        )
        .await
        .unwrap();
        assert!(out.contains("--model"), "{out}");

        // Removing the default endpoint auto-clears the default.
        let out = run_providers_command_with_store(
            &store,
            ProvidersCommand::Remove {
                name: "ollama".to_string(),
            },
        )
        .await
        .unwrap();
        assert!(out.contains("removed"), "{out}");
        let cfg = store.load().unwrap();
        assert!(cfg.settings.endpoints.is_empty());
        assert_eq!(cfg.settings.default_endpoint, None);

        // Cloud-id remove unsets the credential (test via a set first).
        store.set_key("openai_api_key", "sk-x").unwrap();
        let out = run_providers_command_with_store(
            &store,
            ProvidersCommand::Remove {
                name: "openai".to_string(),
            },
        )
        .await
        .unwrap();
        assert!(out.contains("credentials"), "{out}");
        let cfg = store.load().unwrap();
        assert_eq!(cfg.credentials.openai_api_key, None);

        // Unknown remove errors.
        let err = run_providers_command_with_store(
            &store,
            ProvidersCommand::Remove {
                name: "ghost".to_string(),
            },
        )
        .await
        .expect_err("unknown remove");
        assert!(err.contains("Nothing to remove"), "{err}");
    }

    #[tokio::test]
    async fn test_list_shows_via_gateway_section() {
        let (_tmp, store) = temp_store();

        // Mock gateway: /v1/providers requires the bearer key the endpoint holds.
        let app = axum::Router::new().route(
            "/v1/providers",
            axum::routing::get(|headers: axum::http::HeaderMap| async move {
                let auth_ok = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(|v| v == "Bearer vk-gateway-test")
                    .unwrap_or(false);
                if !auth_ok {
                    return (
                        axum::http::StatusCode::UNAUTHORIZED,
                        axum::Json(serde_json::json!({"error": "unauthorized"})),
                    );
                }
                (
                    axum::http::StatusCode::OK,
                    axum::Json(serde_json::json!([
                        {"name": "nim", "preset_id": "nim", "kind": "custom", "is_active": true, "api_key_configured": true},
                        {"name": "ollama", "preset_id": "ollama", "kind": "local", "is_active": true, "api_key_configured": false}
                    ])),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut cfg = store.load().unwrap();
        crate::config::upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "gateway".to_string(),
                base_url: format!("http://{addr}"),
                api_key: Some("vk-gateway-test".to_string()),
                kind: Some("gateway".to_string()),
                headers: None,
            },
        )
        .unwrap();
        store.save(&cfg).unwrap();

        let out = run_providers_command_with_store(&store, ProvidersCommand::List)
            .await
            .unwrap();
        assert!(out.contains("Via gateway"), "{out}");
        assert!(out.contains("nim [custom]"), "{out}");
        assert!(
            !out.contains("vk-gateway-test"),
            "gateway key must never print: {out}"
        );
    }

    #[tokio::test]
    async fn test_list_via_gateway_all_inactive_shows_none() {
        let (_tmp, store) = temp_store();

        // Mock gateway: only an inactive provider — the section must say
        // "(none configured on gateway)", not a bare header.
        let app = axum::Router::new().route(
            "/v1/providers",
            axum::routing::get(|| async move {
                (
                    axum::http::StatusCode::OK,
                    axum::Json(serde_json::json!([
                        {"name": "retired", "preset_id": "nim", "kind": "custom", "is_active": false, "api_key_configured": false}
                    ])),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut cfg = store.load().unwrap();
        crate::config::upsert_endpoint(
            &mut cfg,
            EndpointConfig {
                name: "gateway".to_string(),
                base_url: format!("http://{addr}"),
                api_key: Some("vk-gateway-test".to_string()),
                kind: Some("gateway".to_string()),
                headers: None,
            },
        )
        .unwrap();
        store.save(&cfg).unwrap();

        let out = run_providers_command_with_store(&store, ProvidersCommand::List)
            .await
            .unwrap();
        assert!(
            out.contains("(none configured on gateway)"),
            "all-inactive gateway pool must render the none line: {out}"
        );
        assert!(!out.contains("retired"), "{out}");
    }

    #[tokio::test]
    async fn test_list_output_includes_sections() {
        let (_tmp, store) = temp_store();

        let out = run_providers_command_with_store(&store, ProvidersCommand::List)
            .await
            .unwrap();
        assert!(out.contains("Providers:"), "{out}");
        assert!(out.contains("Presets"), "{out}");
        assert!(out.contains("ollama"), "{out}");
        assert!(out.contains("opencode-go"), "{out}");
    }
}
