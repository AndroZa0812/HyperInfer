//! Local runtime auto-probe for onboarding.
//!
//! Detects locally running LLM backends (Ollama, llama-server, LM Studio)
//! and reports their reachability and available models.

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Target to probe for a local runtime.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeTarget {
    pub name: String,
    pub kind: String,
    pub base_url: String,
}

/// Result of probing a single runtime.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedRuntime {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub reachable: bool,
    pub models: Vec<String>,
    pub latency_ms: u64,
}

/// Response for the onboarding probe endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnboardingProbeResponse {
    pub runtimes: Vec<DetectedRuntime>,
    pub any_provider_configured: bool,
}

/// Default local probe targets.
pub fn default_local_probe_targets() -> Vec<ProbeTarget> {
    vec![
        ProbeTarget {
            name: "Ollama".to_string(),
            kind: "ollama".to_string(),
            base_url: "http://127.0.0.1:11434".to_string(),
        },
        ProbeTarget {
            name: "llama-server".to_string(),
            kind: "llama_server".to_string(),
            base_url: "http://127.0.0.1:9931".to_string(),
        },
        ProbeTarget {
            name: "llama-server".to_string(),
            kind: "llama_server".to_string(),
            base_url: "http://127.0.0.1:8080".to_string(),
        },
        ProbeTarget {
            name: "LM Studio".to_string(),
            kind: "lm_studio".to_string(),
            base_url: "http://127.0.0.1:1234".to_string(),
        },
    ]
}

/// Probe all targets concurrently and return detected runtimes.
pub async fn probe_local_runtimes(
    targets: &[ProbeTarget],
    timeout: Duration,
) -> Vec<DetectedRuntime> {
    // Clamp timeout to at most 500ms
    let effective_timeout = if timeout > Duration::from_millis(500) {
        Duration::from_millis(500)
    } else {
        timeout
    };

    let client = match reqwest::Client::builder()
        .timeout(effective_timeout)
        .build()
    {
        Ok(c) => c,
        Err(_) => return vec![],
    };

    let futures = targets.iter().map(|target| {
        let client = client.clone();
        let target = target.clone();
        async move {
            let start = std::time::Instant::now();
            let result = probe_single(&client, &target).await;
            let elapsed = start.elapsed();
            DetectedRuntime {
                name: target.name,
                kind: target.kind,
                base_url: target.base_url,
                reachable: result.is_some(),
                models: result.unwrap_or_default(),
                latency_ms: elapsed.as_millis() as u64,
            }
        }
    });

    join_all(futures).await
}

async fn probe_single(client: &reqwest::Client, target: &ProbeTarget) -> Option<Vec<String>> {
    if target.kind == "ollama" {
        // Try Ollama's /api/tags endpoint first
        if let Ok(models) = fetch_ollama_models(client, &target.base_url).await {
            return Some(models);
        }
        // Fallback to OpenAI-compatible endpoint
        if let Ok(models) = fetch_openai_models(client, &target.base_url).await {
            return Some(models);
        }
    } else {
        // OpenAI-compatible endpoint
        if let Ok(models) = fetch_openai_models(client, &target.base_url).await {
            return Some(models);
        }
    }
    None
}

async fn fetch_ollama_models(
    client: &reqwest::Client,
    base_url: &str,
) -> Result<Vec<String>, reqwest::Error> {
    let url = format!("{}/api/tags", base_url);
    let resp = client.get(&url).send().await?.error_for_status()?;
    let body: serde_json::Value = resp.json().await?;
    let models = body["models"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["name"].as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    Ok(models)
}

async fn fetch_openai_models(
    client: &reqwest::Client,
    base_url: &str,
) -> Result<Vec<String>, reqwest::Error> {
    let url = format!("{}/v1/models", base_url);
    let resp = client.get(&url).send().await?.error_for_status()?;
    let body: serde_json::Value = resp.json().await?;
    let models = body["data"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;
    use std::net::SocketAddr;

    async fn start_mock_server(handler: axum::Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, handler).await.unwrap();
        });
        addr
    }

    #[tokio::test]
    async fn test_probe_mock_ollama_and_openai_servers() {
        // Mock Ollama server
        let ollama_router = Router::new().route(
            "/api/tags",
            get(|| async {
                axum::Json(serde_json::json!({
                    "models": [{"name": "qwen2.5-coder:7b"}]
                }))
            }),
        );
        let ollama_addr = start_mock_server(ollama_router).await;

        // Mock OpenAI-compatible server
        let openai_router = Router::new().route(
            "/v1/models",
            get(|| async {
                axum::Json(serde_json::json!({
                    "data": [{"id": "local-coder-27b"}]
                }))
            }),
        );
        let openai_addr = start_mock_server(openai_router).await;

        let targets = vec![
            ProbeTarget {
                name: "Mock Ollama".to_string(),
                kind: "ollama".to_string(),
                base_url: format!("http://{}", ollama_addr),
            },
            ProbeTarget {
                name: "Mock OpenAI".to_string(),
                kind: "llama_server".to_string(),
                base_url: format!("http://{}", openai_addr),
            },
            ProbeTarget {
                name: "Closed Port".to_string(),
                kind: "lm_studio".to_string(),
                base_url: "http://127.0.0.1:1".to_string(),
            },
        ];

        let results = probe_local_runtimes(&targets, Duration::from_millis(500)).await;

        assert_eq!(results.len(), 3);

        // Ollama should be reachable with model
        assert!(results[0].reachable);
        assert_eq!(results[0].models, vec!["qwen2.5-coder:7b"]);

        // OpenAI-compatible should be reachable with model
        assert!(results[1].reachable);
        assert_eq!(results[1].models, vec!["local-coder-27b"]);

        // Closed port should be unreachable
        assert!(!results[2].reachable);
        assert!(results[2].models.is_empty());
    }

    #[tokio::test]
    async fn test_probe_respects_500ms_timeout() {
        // Server that sleeps longer than the timeout
        let slow_router = Router::new().route(
            "/v1/models",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                axum::Json(serde_json::json!({
                    "data": [{"id": "slow-model"}]
                }))
            }),
        );
        let slow_addr = start_mock_server(slow_router).await;

        let targets = vec![ProbeTarget {
            name: "Slow Server".to_string(),
            kind: "llama_server".to_string(),
            base_url: format!("http://{}", slow_addr),
        }];

        let start = std::time::Instant::now();
        let results = probe_local_runtimes(&targets, Duration::from_millis(200)).await;
        let elapsed = start.elapsed();

        assert_eq!(results.len(), 1);
        assert!(!results[0].reachable);
        assert!(elapsed < Duration::from_millis(600));
    }
}
