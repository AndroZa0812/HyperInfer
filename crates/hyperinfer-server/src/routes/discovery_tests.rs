use super::*;
use crate::auth::{auth_middleware, create_auth_token};
use crate::standalone::InMemoryDb;
use axum::{
    middleware,
    routing::{get, post},
    Router,
};
use axum_test::TestServer;
use chrono::Utc;
use hyperinfer_core::User;
use std::sync::LazyLock;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

// Serialize env var tests to avoid races
static ENV_MUTEX: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[test]
fn test_parse_ollama_tags() {
    let raw = r#"{
        "models": [
            {
                "name": "llama3:8b",
                "digest": "abc123",
                "size": 4700000000,
                "modified_at": "2024-01-01T00:00:00Z"
            },
            {
                "name": "mistral:7b",
                "digest": "def456",
                "size": 4100000000
            }
        ]
    }"#;

    let models = parse_ollama_tags(raw).unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "llama3:8b");
    assert_eq!(models[0].provider, "ollama");
    assert_eq!(models[1].id, "mistral:7b");
}

#[test]
fn test_parse_ollama_show_context_window_model_info() {
    let raw = r#"{
        "model_info": {
            "general.context_length": 8192,
            "general.architecture": "llama"
        }
    }"#;
    assert_eq!(parse_ollama_show_context_window(raw), Some(8192));
}

#[test]
fn test_parse_ollama_show_context_window_num_ctx() {
    let raw = r#"{
        "model_info": {
            "num_ctx": 4096
        }
    }"#;
    assert_eq!(parse_ollama_show_context_window(raw), Some(4096));
}

#[test]
fn test_parse_ollama_show_context_window_parameters() {
    let raw = r#"{
        "parameters": "num_ctx 2048\nnum_batch 512"
    }"#;
    assert_eq!(parse_ollama_show_context_window(raw), Some(2048));
}

#[test]
fn test_parse_openai_models() {
    let raw = r#"{
        "data": [
            {
                "id": "llama-3-8b-instruct",
                "max_model_len": 8192
            },
            {
                "id": "qwen-7b",
                "context_length": 4096
            }
        ]
    }"#;

    let models = parse_openai_models("vllm", raw).unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "llama-3-8b-instruct");
    assert_eq!(models[0].provider, "vllm");
    assert_eq!(models[0].context_window, Some(8192));
    assert_eq!(models[1].context_window, Some(4096));
}

#[test]
fn test_builtin_provider_presets() {
    let presets = super::super::provider_presets::builtin_provider_presets();
    assert_eq!(presets.len(), 13);

    let ids: Vec<&str> = presets.iter().map(|p| p.id.as_str()).collect();
    for id in [
        "openai",
        "anthropic",
        "gemini",
        "ollama",
        "llamacpp",
        "vllm",
        "lmstudio",
        "openai-compatible",
        "nim",
        "nim-local",
        "opencode-zen",
        "opencode-go",
        "nous-portal",
    ] {
        assert!(ids.contains(&id), "missing preset {id}");
    }

    // Check local providers
    let ollama = presets.iter().find(|p| p.id == "ollama").unwrap();
    assert!(ollama.is_local);
    assert!(!ollama.api_key_required);
    assert!(ollama.default_zero_cost);

    // Check cloud providers
    let openai = presets.iter().find(|p| p.id == "openai").unwrap();
    assert!(!openai.is_local);
    assert!(openai.api_key_required);
    assert!(!openai.default_zero_cost);

    // Shared-catalog additions: generic compatible endpoints are custom-kind
    // (an arbitrary remote endpoint is not local), and only OpenCode Go
    // requires a per-client session header.
    let compatible = presets
        .iter()
        .find(|p| p.id == "openai-compatible")
        .unwrap();
    assert!(!compatible.is_local);
    let go = presets.iter().find(|p| p.id == "opencode-go").unwrap();
    assert!(go.requires_session_header);
    assert_eq!(
        presets.iter().filter(|p| p.requires_session_header).count(),
        1
    );
    let portal = presets.iter().find(|p| p.id == "nous-portal").unwrap();
    assert!(portal.enabled);
}

#[test]
fn test_find_provider_preset_normalization() {
    use super::super::provider_presets::find_provider_preset;

    assert!(find_provider_preset("llama.cpp").is_some());
    assert!(find_provider_preset("lm-studio").is_some());
    assert!(find_provider_preset("google").is_some());
    assert!(find_provider_preset("OLLAMA").is_some());
    assert!(find_provider_preset("nvidia").is_some());
    assert!(find_provider_preset("Go").is_some());
    assert!(find_provider_preset("zen").is_some());
    assert!(find_provider_preset("unknown").is_none());
}

async fn build_test_server() -> (TestServer, InMemoryDb) {
    let db = InMemoryDb::new();
    let jwt_secret = "test-secret-12345678901234567890";

    let catalog = hyperinfer_core::catalog::ModelCatalog::default();
    let catalog_state = crate::routes::catalog::CatalogState::with_catalog(catalog);

    let app = Router::new()
        .route(
            "/v1/admin/providers",
            get(crate::routes::provider_presets::list_provider_presets),
        )
        .route(
            "/v1/admin/catalog/providers",
            get(crate::routes::provider_presets::list_provider_presets),
        )
        .route(
            "/v1/admin/catalog/discover",
            post(crate::routes::catalog::discover_provider_models),
        )
        .route(
            "/v1/admin/catalog",
            get(crate::routes::catalog::get_admin_catalog),
        )
        .layer(middleware::from_fn_with_state(
            std::sync::Arc::new(jwt_secret.to_string()),
            auth_middleware,
        ))
        .with_state(catalog_state);

    let server = TestServer::new(app);
    (server, db)
}

#[tokio::test]
async fn test_list_provider_presets() {
    let (server, _db) = build_test_server().await;
    let user = User {
        id: "test-user".to_string(),
        team_id: "test-team".to_string(),
        email: "test@example.com".to_string(),
        role: "admin".to_string(),
        password_hash: None,
        created_at: Utc::now(),
    };
    let token = create_auth_token(&user, "test-secret-12345678901234567890", 3600).unwrap();

    let resp = server
        .get("/v1/admin/providers")
        .add_header("Authorization", format!("Bearer {token}"))
        .await;

    assert_eq!(resp.status_code(), 200);
    let body: serde_json::Value = resp.json();
    let providers = body["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 13);
}

#[tokio::test]
async fn test_discover_via_saved_provider_instance_resolves_secret_server_side() {
    use hyperinfer_core::{CreateProviderInstanceRequest, Database as _};

    let _guard = ENV_MUTEX.lock().await;
    std::env::set_var("ALLOW_LOCALHOST_UPSTREAMS", "true");

    // Mock upstream: only answers when BOTH the session header and the
    // bearer key from the saved instance are present.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(_) => return,
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                let ok = request.contains("x-opencode-session: ses_e2e")
                    && request.contains("authorization: bearer oc_sk-e2e");
                let (status, body) = if ok {
                    ("200 OK", r#"{"data":[{"id":"glm-5.3"}]}"#.to_string())
                } else {
                    (
                        "401 Unauthorized",
                        r#"{"error":"missing headers"}"#.to_string(),
                    )
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });

    // Saved instance holding the secret + session header.
    let db = InMemoryDb::new();
    let instance = db
        .create_provider_instance(CreateProviderInstanceRequest {
            name: "go".to_string(),
            preset_id: Some("opencode-go".to_string()),
            kind: Some("gateway".to_string()),
            base_url: Some(format!("http://{upstream_addr}")),
            api_key_ref: Some("oc_sk-e2e".to_string()),
            headers: Some(serde_json::json!({"x-opencode-session": "ses_e2e"})),
            is_active: true,
        })
        .await
        .unwrap();

    let db_for_resolver = db.clone();
    let catalog_state = crate::routes::catalog::CatalogState::with_catalog(
        hyperinfer_core::catalog::ModelCatalog::default(),
    )
    .with_provider_resolver(std::sync::Arc::new(move |id| {
        let db = db_for_resolver.clone();
        Box::pin(async move { db.get_provider_instance(&id).await })
    }));

    let jwt_secret = "test-secret-12345678901234567890";
    let app = Router::new()
        .route(
            "/v1/admin/catalog/discover",
            post(crate::routes::catalog::discover_provider_models),
        )
        .layer(middleware::from_fn_with_state(
            std::sync::Arc::new(jwt_secret.to_string()),
            auth_middleware,
        ))
        .with_state(catalog_state);
    let server = TestServer::new(app);

    let user = User {
        id: "test-user".to_string(),
        team_id: "test-team".to_string(),
        email: "test@example.com".to_string(),
        role: "admin".to_string(),
        password_hash: None,
        created_at: Utc::now(),
    };
    let token = create_auth_token(&user, jwt_secret, 3600).unwrap();

    // No key and no base_url in the request — the server resolves both
    // (plus headers) from the saved instance row.
    let resp = server
        .post("/v1/admin/catalog/discover")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "provider": "opencode-go",
            "provider_instance_id": instance.id,
        }))
        .await;
    assert_eq!(resp.status_code(), 200, "body: {}", resp.text());
    let body: serde_json::Value = resp.json();
    let models = body.as_array().expect("enriched models array");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["id"].as_str().unwrap(), "glm-5.3");
}

#[tokio::test]
async fn test_discover_via_custom_keyless_local_instance() {
    use hyperinfer_core::{CreateProviderInstanceRequest, Database as _};

    let _guard = ENV_MUTEX.lock().await;
    std::env::set_var("ALLOW_LOCALHOST_UPSTREAMS", "true");

    // Mock OpenAI-compatible upstream at /v1/models (no auth required).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(_) => return,
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let _ = stream.read(&mut buf).await.unwrap_or(0);
                let body = r#"{"data":[{"id":"local-model"}]}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });

    // Custom instance: no preset, kind=local, no key.
    let db = InMemoryDb::new();
    let instance = db
        .create_provider_instance(CreateProviderInstanceRequest {
            name: "my-local".to_string(),
            preset_id: None,
            kind: Some("local".to_string()),
            base_url: Some(format!("http://{upstream_addr}")),
            api_key_ref: None,
            headers: None,
            is_active: true,
        })
        .await
        .unwrap();

    let db_for_resolver = db.clone();
    let catalog_state = crate::routes::catalog::CatalogState::with_catalog(
        hyperinfer_core::catalog::ModelCatalog::default(),
    )
    .with_provider_resolver(std::sync::Arc::new(move |id| {
        let db = db_for_resolver.clone();
        Box::pin(async move { db.get_provider_instance(&id).await })
    }));

    let jwt_secret = "test-secret-12345678901234567890";
    let app = Router::new()
        .route(
            "/v1/admin/catalog/discover",
            post(crate::routes::catalog::discover_provider_models),
        )
        .layer(middleware::from_fn_with_state(
            std::sync::Arc::new(jwt_secret.to_string()),
            auth_middleware,
        ))
        .with_state(catalog_state);
    let server = TestServer::new(app);

    let user = User {
        id: "test-user".to_string(),
        team_id: "test-team".to_string(),
        email: "test@example.com".to_string(),
        role: "admin".to_string(),
        password_hash: None,
        created_at: Utc::now(),
    };
    let token = create_auth_token(&user, jwt_secret, 3600).unwrap();

    let resp = server
        .post("/v1/admin/catalog/discover")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "provider": "my-local",
            "provider_instance_id": instance.id,
        }))
        .await;
    assert_eq!(resp.status_code(), 200, "body: {}", resp.text());
    let body: serde_json::Value = resp.json();
    let models = body.as_array().expect("enriched models array");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["id"].as_str().unwrap(), "local-model");
    assert!(models[0]["is_local"].as_bool().unwrap());

    std::env::remove_var("ALLOW_LOCALHOST_UPSTREAMS");
}

#[tokio::test]
async fn test_discover_ollama() {
    let _guard = ENV_MUTEX.lock().await;
    std::env::set_var("ALLOW_LOCALHOST_UPSTREAMS", "true");

    // Start mock Ollama server
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = tokio::io::BufReader::new(stream);
        let mut buf = [0u8; 4096];
        let _ = reader.read(&mut buf).await.unwrap();

        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{}",
            r#"{"models":[{"name":"llama3:8b","digest":"abc","size":4700000000}]}"#
        );
        let mut stream = reader.into_inner();
        stream.write_all(response.as_bytes()).await.unwrap();
    });

    let (server, _db) = build_test_server().await;
    let user = User {
        id: "test-user".to_string(),
        team_id: "test-team".to_string(),
        email: "test@example.com".to_string(),
        role: "admin".to_string(),
        password_hash: None,
        created_at: Utc::now(),
    };
    let token = create_auth_token(&user, "test-secret-12345678901234567890", 3600).unwrap();

    let resp = server
        .post("/v1/admin/catalog/discover")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "provider": "ollama",
            "base_url": format!("http://127.0.0.1:{}", addr.port())
        }))
        .await;

    assert_eq!(resp.status_code(), 200);
    let body: serde_json::Value = resp.json();
    assert!(body.is_array());
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["id"], "llama3:8b");
    assert_eq!(body[0]["source"], "discovered:ollama");
    assert_eq!(body[0]["is_local"], true);

    std::env::remove_var("ALLOW_LOCALHOST_UPSTREAMS");
}

#[tokio::test]
async fn test_discover_vllm_with_tokenizer() {
    let _guard = ENV_MUTEX.lock().await;
    std::env::set_var("ALLOW_LOCALHOST_UPSTREAMS", "true");

    // Start mock vLLM server
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut reader = tokio::io::BufReader::new(stream);
                let mut buf = [0u8; 8192];
                let n = reader.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..n]);

                let (status, body) = if request.starts_with("POST /tokenize") {
                    (
                        "200 OK",
                        r#"{"count":2,"tokens":[1,2],"max_model_len":8192}"#,
                    )
                } else {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"llama-3-8b","max_model_len":8192}]}"#,
                    )
                };

                let body_bytes = body.as_bytes();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_bytes.len(),
                    body
                );

                let mut stream = reader.into_inner();
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.flush().await.unwrap();
                stream.shutdown().await.unwrap();
            });
        }
    });

    let (server, _db) = build_test_server().await;
    let user = User {
        id: "test-user".to_string(),
        team_id: "test-team".to_string(),
        email: "test@example.com".to_string(),
        role: "admin".to_string(),
        password_hash: None,
        created_at: Utc::now(),
    };
    let token = create_auth_token(&user, "test-secret-12345678901234567890", 3600).unwrap();

    let resp = server
        .post("/v1/admin/catalog/discover")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "provider": "vllm",
            "base_url": format!("http://127.0.0.1:{}", addr.port())
        }))
        .await;

    assert_eq!(resp.status_code(), 200);
    let body: serde_json::Value = resp.json();
    assert_eq!(body[0]["id"], "llama-3-8b");
    assert_eq!(body[0]["source"], "discovered:vllm");
    assert_eq!(body[0]["tokenizer_source"], "provider");
    assert_eq!(body[0]["tokenizer_supported"], true);

    std::env::remove_var("ALLOW_LOCALHOST_UPSTREAMS");
}

#[tokio::test]
async fn test_discover_unreachable_upstream() {
    let _guard = ENV_MUTEX.lock().await;
    std::env::set_var("ALLOW_LOCALHOST_UPSTREAMS", "true");
    let (server, _db) = build_test_server().await;
    let user = User {
        id: "test-user".to_string(),
        team_id: "test-team".to_string(),
        email: "test@example.com".to_string(),
        role: "admin".to_string(),
        password_hash: None,
        created_at: Utc::now(),
    };
    let token = create_auth_token(&user, "test-secret-12345678901234567890", 3600).unwrap();

    let resp = server
        .post("/v1/admin/catalog/discover")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "provider": "vllm",
            "base_url": "http://127.0.0.1:59999"
        }))
        .await;

    assert_eq!(resp.status_code(), 502);
    drop(_guard);
}

#[tokio::test]
async fn test_localhost_blocked_without_env() {
    let _guard = ENV_MUTEX.lock().await;
    std::env::remove_var("ALLOW_LOCALHOST_UPSTREAMS");
    std::env::remove_var("ALLOW_LOCALHOST_PROVIDERS");

    let (server, _db) = build_test_server().await;
    let user = User {
        id: "test-user".to_string(),
        team_id: "test-team".to_string(),
        email: "test@example.com".to_string(),
        role: "admin".to_string(),
        password_hash: None,
        created_at: Utc::now(),
    };
    let token = create_auth_token(&user, "test-secret-12345678901234567890", 3600).unwrap();

    let resp = server
        .post("/v1/admin/catalog/discover")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "provider": "ollama",
            "base_url": "http://localhost:11434"
        }))
        .await;

    assert_eq!(resp.status_code(), 400);
    let body = resp.text();
    assert!(body.contains("ALLOW_LOCALHOST_UPSTREAMS"));
    drop(_guard);
}

#[tokio::test]
async fn test_discover_resolver_invalid_uuid_returns_400() {
    let catalog_state = crate::routes::catalog::CatalogState::with_catalog(
        hyperinfer_core::catalog::ModelCatalog::default(),
    )
    .with_provider_resolver(std::sync::Arc::new(move |_id| {
        Box::pin(async move { Err(hyperinfer_core::DbError::InvalidUuid) })
    }));

    let jwt_secret = "test-secret-12345678901234567890";
    let app = Router::new()
        .route(
            "/v1/admin/catalog/discover",
            post(crate::routes::catalog::discover_provider_models),
        )
        .layer(middleware::from_fn_with_state(
            std::sync::Arc::new(jwt_secret.to_string()),
            auth_middleware,
        ))
        .with_state(catalog_state);
    let server = TestServer::new(app);

    let user = User {
        id: "test-user".to_string(),
        team_id: "test-team".to_string(),
        email: "test@example.com".to_string(),
        role: "admin".to_string(),
        password_hash: None,
        created_at: Utc::now(),
    };
    let token = create_auth_token(&user, jwt_secret, 3600).unwrap();

    let resp = server
        .post("/v1/admin/catalog/discover")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "provider": "openai",
            "provider_instance_id": "not-a-uuid"
        }))
        .await;
    assert_eq!(resp.status_code(), 400);
    let body = resp.text();
    assert!(body.contains("invalid provider instance id"));
}

#[tokio::test]
async fn test_discover_resolver_db_error_returns_503() {
    let catalog_state = crate::routes::catalog::CatalogState::with_catalog(
        hyperinfer_core::catalog::ModelCatalog::default(),
    )
    .with_provider_resolver(std::sync::Arc::new(move |_id| {
        Box::pin(async move { Err(hyperinfer_core::DbError::Sqlx(sqlx::Error::PoolTimedOut)) })
    }));

    let jwt_secret = "test-secret-12345678901234567890";
    let app = Router::new()
        .route(
            "/v1/admin/catalog/discover",
            post(crate::routes::catalog::discover_provider_models),
        )
        .layer(middleware::from_fn_with_state(
            std::sync::Arc::new(jwt_secret.to_string()),
            auth_middleware,
        ))
        .with_state(catalog_state);
    let server = TestServer::new(app);

    let user = User {
        id: "test-user".to_string(),
        team_id: "test-team".to_string(),
        email: "test@example.com".to_string(),
        role: "admin".to_string(),
        password_hash: None,
        created_at: Utc::now(),
    };
    let token = create_auth_token(&user, jwt_secret, 3600).unwrap();

    let resp = server
        .post("/v1/admin/catalog/discover")
        .add_header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "provider": "openai",
            "provider_instance_id": "some-uuid"
        }))
        .await;
    assert_eq!(resp.status_code(), 503);
    let body = resp.text();
    assert!(body.contains("provider instance lookup failed"));
}
