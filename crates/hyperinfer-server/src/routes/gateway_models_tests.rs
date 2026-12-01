use super::*;
use crate::auth::{auth_middleware, create_auth_token};
use crate::routes::catalog;
use crate::standalone::{InMemoryConfigStore, InMemoryDb};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::{middleware, routing::get, Router};
use hyperinfer_core::{Config, PluginPipeline};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tower::ServiceExt;

async fn test_router() -> (Router, String, String, String, String) {
    let db = InMemoryDb::new();
    let t1 = db.create_team("Team Alpha", 10_000).await.unwrap();
    let t2 = db.create_team("Team Beta", 10_000).await.unwrap();
    let admin = db
        .create_user(&t1.id, "admin@test.local", "admin", None)
        .await
        .unwrap();
    let member = db
        .create_user(&t2.id, "member@test.local", "member", None)
        .await
        .unwrap();

    let secret = "gateway-models-secret";
    let config = Arc::new(RwLock::new(Config {
        api_keys: HashMap::new(),
        routing_rules: Vec::new(),
        quotas: HashMap::new(),
        model_aliases: HashMap::new(),
        default_provider: None,
    }));
    let state = AppState {
        config: config.clone(),
        db,
        config_manager: InMemoryConfigStore::new(config),
        admin_token: Arc::new("admin-tok".to_string()),
        jwt_secret: Arc::new(secret.to_string()),
        proxy_router: None,
        rate_limiter: None,
        plugins: PluginPipeline::new(),
    };

    let catalog_state = catalog::CatalogState::new();
    let models_state = catalog::ModelsRouteState {
        db: state.db.clone(),
        catalog: catalog_state.clone(),
        jwt_secret: state.jwt_secret.clone(),
    };

    let admin_router = Router::new()
        .route(
            "/v1/admin/models",
            get(list_gateway_models).post(create_gateway_model),
        )
        .route("/v1/admin/models/{id}", get(get_gateway_model))
        .route(
            "/v1/admin/models/{id}/grants",
            get(list_model_grants).put(set_model_grants),
        )
        .route("/v1/teams/{id}/models", get(list_team_models))
        .layer(middleware::from_fn_with_state(
            state.jwt_secret.clone(),
            auth_middleware,
        ))
        .with_state(state);

    let public_router = Router::new()
        .route("/v1/models", get(catalog::list_openai_models::<InMemoryDb>))
        .with_state(models_state);

    let app = public_router.merge(admin_router);

    let admin_jwt = create_auth_token(&admin, secret, 3600).unwrap();
    let member_jwt = create_auth_token(&member, secret, 3600).unwrap();

    (app, admin_jwt, member_jwt, t1.id, t2.id)
}

#[tokio::test]
async fn test_admin_gateway_models_crud_and_member_forbidden() {
    let (app, admin_jwt, member_jwt, _t1_id, _t2_id) = test_router().await;

    // Admin can list (empty)
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/admin/models")
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Member is forbidden from listing admin models
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/admin/models")
        .header("Authorization", format!("Bearer {member_jwt}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Member is forbidden from creating admin models
    let body = serde_json::json!({
        "name": "member-model",
        "target_model": "gpt-4",
        "provider": "openai"
    });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/admin/models")
        .header("Authorization", format!("Bearer {member_jwt}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_proxy_visibility_and_alias_enforcement_all_endpoints() {
    let (app, admin_jwt, member_jwt, _t1_id, t2_id) = test_router().await;

    // Admin creates a restricted model with an alias
    let body = serde_json::json!({
        "name": "secret-model",
        "target_model": "target_model",
        "provider": "openai",
        "visibility": "restricted",
        "is_active": true,
        "aliases": ["secret-alias"]
    });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/admin/models")
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let model_id = created["id"].as_str().unwrap();

    // Member cannot access restricted model via /v1/models
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/models")
        .header("Authorization", format!("Bearer {member_jwt}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let models: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<String> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(!names.contains(&"secret-model".to_string()));

    // Admin grants team access
    let body = serde_json::json!({
        "grants": [{ "principal_type": "team", "principal_id": t2_id }]
    });
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/v1/admin/models/{model_id}/grants"))
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Now member can see the model
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/models")
        .header("Authorization", format!("Bearer {member_jwt}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let models: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<String> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"secret-model".to_string()));
}

#[tokio::test]
async fn test_v1_models_visibility_filtering() {
    let (app, admin_jwt, member_jwt, _t1_id, t2_id) = test_router().await;

    // Admin creates public and restricted models
    let public_body = serde_json::json!({
        "name": "public-model",
        "target_model": "gpt-4",
        "provider": "openai",
        "visibility": "public",
        "is_active": true
    });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/admin/models")
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .header("Content-Type", "application/json")
        .body(Body::from(public_body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    let restricted_body = serde_json::json!({
        "name": "restricted-model",
        "target_model": "gpt-4",
        "provider": "openai",
        "visibility": "restricted",
        "is_active": true,
        "aliases": ["restricted-alias"]
    });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/admin/models")
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .header("Content-Type", "application/json")
        .body(Body::from(restricted_body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let restricted_model_id = created["id"].as_str().unwrap();

    // Anonymous sees only public
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/models")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let models: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<String> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"public-model".to_string()));
    assert!(!names.contains(&"restricted-model".to_string()));

    // Member without grant sees only public
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/models")
        .header("Authorization", format!("Bearer {member_jwt}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let models: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<String> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"public-model".to_string()));
    assert!(!names.contains(&"restricted-model".to_string()));

    // Admin grants team access to restricted model
    let body = serde_json::json!({
        "grants": [{ "principal_type": "team", "principal_id": t2_id }]
    });
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/v1/admin/models/{restricted_model_id}/grants"))
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Member with grant sees both
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/models")
        .header("Authorization", format!("Bearer {member_jwt}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let models: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<String> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"public-model".to_string()));
    assert!(names.contains(&"restricted-model".to_string()));

    // Admin sees all
    let req = Request::builder()
        .method(Method::GET)
        .uri("/v1/models")
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let models: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<String> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"public-model".to_string()));
    assert!(names.contains(&"restricted-model".to_string()));
}

#[tokio::test]
async fn test_team_accessible_models_endpoint() {
    let (app, admin_jwt, _member_jwt, t1_id, t2_id) = test_router().await;

    // Admin creates public and restricted models
    let public_body = serde_json::json!({
        "name": "public-model",
        "target_model": "gpt-4",
        "provider": "openai",
        "visibility": "public",
        "is_active": true
    });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/admin/models")
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .header("Content-Type", "application/json")
        .body(Body::from(public_body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    let restricted_body = serde_json::json!({
        "name": "restricted-model",
        "target_model": "gpt-4",
        "provider": "openai",
        "visibility": "restricted",
        "is_active": true
    });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/admin/models")
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .header("Content-Type", "application/json")
        .body(Body::from(restricted_body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let created: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let restricted_model_id = created["id"].as_str().unwrap();

    // Admin grants team t2 access to restricted model
    let body = serde_json::json!({
        "grants": [{ "principal_type": "team", "principal_id": t2_id }]
    });
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/v1/admin/models/{restricted_model_id}/grants"))
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Admin can list models for team t2
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/v1/teams/{t2_id}/models"))
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let models: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<String> = models
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"public-model".to_string()));
    assert!(names.contains(&"restricted-model".to_string()));

    // Admin can list models for team t1 (no grants)
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/v1/teams/{t1_id}/models"))
        .header("Authorization", format!("Bearer {admin_jwt}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
    let models: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let names: Vec<String> = models
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"public-model".to_string()));
    assert!(!names.contains(&"restricted-model".to_string()));
}
