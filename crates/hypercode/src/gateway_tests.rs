use super::*;
use crate::cli::{run_login_command, CliOptions, LoginCommand};
use crate::config::validate_endpoint_url;
use crate::config::ConfigStore;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

#[test]
fn test_gateway_url_validation_rejects_bad_schemes_and_creds() {
    assert!(validate_endpoint_url("https://gateway.example.com").is_ok());
    assert!(validate_endpoint_url("http://localhost:8080").is_ok());
    assert!(validate_endpoint_url("ftp://example.com").is_err());
    assert!(validate_endpoint_url("https://user:pass@example.com").is_err());
    assert!(validate_endpoint_url("https://example.com:99999").is_err());
}

#[test]
fn test_redact_sensitive_text_and_trajectory_payload() {
    let text =
        "Contact alice@example.com. Key: sk-abc123. Bearer tok_secret. Gateway: vk_live_abcdef";
    let redacted = redact_sensitive_text(text, &[]);
    assert!(!redacted.contains("alice@example.com"));
    assert!(!redacted.contains("sk-abc123"));
    assert!(!redacted.contains("tok_secret"));
    assert!(!redacted.contains("vk_live_abcdef"));

    let mut payload = TrajectorySyncPayload {
        session_key: "sess_123".to_string(),
        agent_name: "test-agent".to_string(),
        model: "gpt-4o".to_string(),
        status: "completed".to_string(),
        title: Some("Test with email user@example.com".to_string()),
        input_tokens: 100,
        cached_input_tokens: 0,
        output_tokens: 50,
        cost_cents: 1.0,
        cache_savings_cents: 0.0,
        trajectory: vec![
            TrajectorySyncEvent {
                timestamp: chrono::Utc::now(),
                kind: "tool_call".to_string(),
                content: "API key sk-test123 used".to_string(),
                tool_name: Some("http_get".to_string()),
                mcp_server: None,
            },
            TrajectorySyncEvent {
                timestamp: chrono::Utc::now(),
                kind: "tool_call".to_string(),
                content: "Gateway key vk_test_abc used".to_string(),
                tool_name: None,
                mcp_server: Some("auth-server".to_string()),
            },
        ],
    };
    redact_trajectory_payload(&mut payload, &[]);
    let payload_str = serde_json::to_string(&payload).unwrap();
    assert!(!payload_str.contains("user@example.com"));
    assert!(!payload_str.contains("sk-test123"));
    assert!(!payload_str.contains("vk_test_abc"));
}

async fn start_mock_gateway(captured: Arc<std::sync::Mutex<Option<serde_json::Value>>>) -> String {
    use axum::extract::Json;
    use axum::http::HeaderMap;

    let auth_config = serde_json::json!({
        "user_id": "u_test", "org_id": "o_test", "role": "admin",
        "pii_redaction_active": true, "fleet_dashboard_url": "https://fleet.example.com"
    });
    let models = serde_json::json!({
        "data": [
            {"id": "gpt-4o", "provider": "openai", "context_window": 128000, "input_cost_per_1m": 2.5, "output_cost_per_1m": 10.0},
            {"id": "claude-3-5-sonnet-20241022", "provider": "anthropic", "context_window": 200000, "input_cost_per_1m": 3.0, "output_cost_per_1m": 15.0}
        ]
    });
    let usage = serde_json::json!({"total_requests": 100, "total_input_tokens": 50000, "total_output_tokens": 10000, "estimated_cost_usd": 1.25});

    let auth_config_clone = auth_config.clone();
    let handle_auth = move || async move {
        (
            HeaderMap::new(),
            serde_json::to_string(&auth_config_clone).unwrap(),
        )
    };

    let models_clone = models.clone();
    let handle_models = move || async move {
        (
            HeaderMap::new(),
            serde_json::to_string(&models_clone).unwrap(),
        )
    };

    let usage_clone = usage.clone();
    let handle_usage = move || async move {
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-remaining-requests", "999".parse().unwrap());
        headers.insert("x-ratelimit-remaining-tokens", "999999".parse().unwrap());
        (headers, serde_json::to_string(&usage_clone).unwrap())
    };

    let captured_clone = captured.clone();
    let handle_sessions = move |Json(body): Json<serde_json::Value>| async move {
        let mut cap = captured_clone.lock().unwrap();
        *cap = Some(body);
        (
            HeaderMap::new(),
            serde_json::to_string(&serde_json::json!({"session_id": "s_test"})).unwrap(),
        )
    };

    let app = axum::Router::new()
        .route("/v1/auth/config", axum::routing::get(handle_auth))
        .route("/v1/models", axum::routing::get(handle_models))
        .route("/v1/usage/summary", axum::routing::get(handle_usage))
        .route("/v1/agent/sessions", axum::routing::post(handle_sessions));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

#[tokio::test]
async fn test_gateway_probe_with_mock_server() {
    let captured = Arc::new(std::sync::Mutex::new(None));
    let base_url = start_mock_gateway(captured).await;

    let client = GatewayClient::new(&base_url, Some("vk_test_secret_123".to_string())).unwrap();
    let probe = timeout(Duration::from_secs(10), client.probe())
        .await
        .unwrap();

    assert!(probe.connected);
    assert!(probe.pii_redaction_active);
    assert_eq!(probe.models.len(), 2);
    assert_eq!(probe.models[0].id, "gpt-4o");
    assert_eq!(probe.rpm_remaining, Some(999));
    assert!(!probe.presets.is_empty());

    let probe_str = format!("{:?}", probe);
    assert!(!probe_str.contains("vk_test_secret_123"));
    assert!(probe_str.contains("vk_t..."));
}

#[tokio::test]
async fn test_gateway_probe_offline_graceful() {
    let client =
        GatewayClient::new("http://127.0.0.1:59999", Some("vk_secret".to_string())).unwrap();
    let probe = timeout(Duration::from_secs(5), client.probe())
        .await
        .unwrap();
    assert!(!probe.connected);
    assert!(probe.error.is_some());
    assert!(!format!("{:?}", probe).contains("vk_secret"));
}

#[tokio::test]
async fn test_trajectory_sync_posts_redacted_payload() {
    let captured = Arc::new(std::sync::Mutex::new(None));
    let base_url = start_mock_gateway(captured.clone()).await;
    let client = GatewayClient::new(&base_url, Some("vk_live_real_secret".to_string())).unwrap();

    let payload = TrajectorySyncPayload {
        session_key: "sess_test".to_string(),
        agent_name: "test-agent".to_string(),
        model: "gpt-4o".to_string(),
        status: "completed".to_string(),
        title: Some("Test with email user@example.com".to_string()),
        input_tokens: 100,
        cached_input_tokens: 0,
        output_tokens: 50,
        cost_cents: 1.0,
        cache_savings_cents: 0.0,
        trajectory: vec![
            TrajectorySyncEvent {
                timestamp: chrono::Utc::now(),
                kind: "tool_call".to_string(),
                content: "API key sk_real_key used".to_string(),
                tool_name: Some("http_get".to_string()),
                mcp_server: None,
            },
            TrajectorySyncEvent {
                timestamp: chrono::Utc::now(),
                kind: "tool_call".to_string(),
                content: "Gateway key vk_live_real_secret used".to_string(),
                tool_name: None,
                mcp_server: Some("auth-server".to_string()),
            },
        ],
    };

    let result = timeout(Duration::from_secs(10), client.sync_trajectory(&payload))
        .await
        .unwrap();
    assert!(result.is_ok());

    let body = captured.lock().unwrap().take().unwrap();
    let body_str = body.to_string();
    assert!(!body_str.contains("vk_live_real_secret"));
    assert!(!body_str.contains("user@example.com"));
    assert!(!body_str.contains("sk_real_key"));
}

#[tokio::test]
async fn test_cli_login_parse_and_run() {
    let opts = CliOptions::parse_from([
        "login",
        "--gateway",
        "https://gateway.example.com",
        "--key",
        "vk_cli_test_key",
    ])
    .unwrap();
    assert!(opts.login_command.is_some());
    let cmd = opts.login_command.as_ref().unwrap();
    assert_eq!(cmd.gateway_url, "https://gateway.example.com");
    assert_eq!(cmd.api_key, "vk_cli_test_key");

    let opts2 = CliOptions::parse_from([
        "login",
        "--url",
        "https://gateway.example.com",
        "--api-key",
        "vk_cli_test_key",
    ])
    .unwrap();
    assert!(opts2.login_command.is_some());

    let err = CliOptions::parse_from(["login", "--gateway", "https://x.com"]).unwrap_err();
    assert!(err.contains("--key"));
    let err = CliOptions::parse_from(["login", "--unknown"]).unwrap_err();
    assert!(err.contains("Unknown flag"));

    let captured = Arc::new(std::sync::Mutex::new(None));
    let base_url = start_mock_gateway(captured).await;

    let tmp = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(tmp.path().to_path_buf());
    let cmd = LoginCommand {
        gateway_url: base_url,
        api_key: "vk_cli_run_secret".to_string(),
    };

    let output = timeout(Duration::from_secs(10), run_login_command(&store, &cmd))
        .await
        .unwrap()
        .unwrap();

    assert!(output.contains("Gateway login successful"));
    assert!(output.contains("[redacted]"));
    assert!(!output.contains("vk_cli_run_secret"));
    assert!(output.contains("Connected: true"));
    assert!(output.contains("Models: 2"));
    assert!(output.contains("PII Redaction: true"));
    assert!(output.contains("Dashboard: https://fleet.example.com"));

    let persisted = store.load().unwrap();
    let gateway = persisted
        .settings
        .endpoints
        .iter()
        .find(|e| e.name == "gateway")
        .expect("gateway endpoint record");
    assert_eq!(gateway.api_key.as_deref(), Some("vk_cli_run_secret"));
    assert_eq!(
        persisted.credentials.gateway_api_key, None,
        "login key must live in the endpoint record, not the legacy credential slot"
    );
}

#[test]
fn test_default_role_presets_uses_custom_catalog_models() {
    let models = vec![
        GatewayModelEntry {
            id: "acme-arch-1".to_string(),
            provider: Some("acme".to_string()),
            context_window: None,
            input_cost_per_1m: None,
            output_cost_per_1m: None,
        },
        GatewayModelEntry {
            id: "acme-fast-1".to_string(),
            provider: Some("acme".to_string()),
            context_window: None,
            input_cost_per_1m: None,
            output_cost_per_1m: None,
        },
    ];

    let presets = default_role_presets(&models);
    assert_eq!(presets.len(), 3);

    // All preset models must come from the custom catalog, never invented IDs
    for preset in &presets {
        for model_id in &[
            &preset.architect_model,
            &preset.editor_model,
            &preset.compaction_model,
        ] {
            assert!(
                models.iter().any(|m| m.id == **model_id),
                "Preset model '{}' not in custom catalog",
                model_id
            );
            assert_ne!(**model_id, "gpt-4o");
            assert_ne!(**model_id, "gpt-4o-mini");
            assert_ne!(**model_id, "ollama/llama3");
        }
    }
}

async fn start_mock_gateway_no_pii_flag() -> String {
    use axum::http::HeaderMap;

    // Auth config WITHOUT pii_redaction_active field
    let auth_config = serde_json::json!({
        "user_id": "u_test", "org_id": "o_test", "role": "admin",
        "fleet_dashboard_url": "https://fleet.example.com"
    });
    let models = serde_json::json!({"data": []});
    let usage = serde_json::json!({"total_requests": 0});

    let auth_config_clone = auth_config.clone();
    let handle_auth = move || async move {
        (
            HeaderMap::new(),
            serde_json::to_string(&auth_config_clone).unwrap(),
        )
    };

    let models_clone = models.clone();
    let handle_models = move || async move {
        (
            HeaderMap::new(),
            serde_json::to_string(&models_clone).unwrap(),
        )
    };

    let usage_clone = usage.clone();
    let handle_usage = move || async move {
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-remaining-requests", "999".parse().unwrap());
        headers.insert("x-ratelimit-remaining-tokens", "999999".parse().unwrap());
        (headers, serde_json::to_string(&usage_clone).unwrap())
    };

    let app = axum::Router::new()
        .route("/v1/auth/config", axum::routing::get(handle_auth))
        .route("/v1/models", axum::routing::get(handle_models))
        .route("/v1/usage/summary", axum::routing::get(handle_usage));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{}", addr)
}

#[test]
fn test_parse_gateway_providers_shapes() {
    // Bare array (the server's shape).
    let bare = serde_json::json!([
        {"name": "nim", "preset_id": "nim", "kind": "custom", "is_active": true, "api_key_configured": true}
    ]);
    let parsed = parse_gateway_providers(&bare);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, "nim");
    assert_eq!(parsed[0].preset_id.as_deref(), Some("nim"));
    assert_eq!(parsed[0].kind, "custom");
    assert!(parsed[0].api_key_configured);

    // Wrapped object + defaults for missing fields.
    let wrapped = serde_json::json!({"providers": [{"name": "ollama"}]});
    let parsed = parse_gateway_providers(&wrapped);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, "ollama");
    assert_eq!(parsed[0].preset_id, None);
    assert_eq!(parsed[0].kind, "custom");
    assert!(parsed[0].is_active);
    assert!(!parsed[0].api_key_configured);

    // Garbage shapes parse to empty, never panic.
    assert!(parse_gateway_providers(&serde_json::json!({"nope": 1})).is_empty());
    assert!(parse_gateway_providers(&serde_json::json!(42)).is_empty());
}

#[tokio::test]
async fn test_gateway_probe_pii_redaction_false_when_unreported() {
    let base_url = start_mock_gateway_no_pii_flag().await;

    let client = GatewayClient::new(&base_url, Some("vk_test_secret".to_string())).unwrap();
    let probe = timeout(Duration::from_secs(10), client.probe())
        .await
        .unwrap();

    assert!(probe.connected);
    assert!(!probe.pii_redaction_active);
}
