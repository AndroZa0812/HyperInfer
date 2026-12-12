use std::time::Duration;

use axum::http::StatusCode;

use super::discovery::{
    build_discovery_client, parse_ollama_show_context_window, parse_ollama_tags,
    parse_openai_models, DiscoveredModel, LocalDiscoveryResult,
};

pub async fn discover_local_or_compatible(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
    allow_localhost: bool,
    extra_headers: &[(String, String)],
) -> Result<LocalDiscoveryResult, (StatusCode, String)> {
    if let Err(e) = crate::proxy::validate_base_url(base_url, allow_localhost) {
        if crate::proxy::is_localhost_url(base_url) && !allow_localhost {
            return Err((
                StatusCode::BAD_REQUEST,
                "Localhost upstreams are blocked by default. Set ALLOW_LOCALHOST_UPSTREAMS=true to allow local provider discovery.".to_string(),
            ));
        }
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Invalid or blocked base_url: {e}"),
        ));
    }

    let timeout = Duration::from_secs(10);
    let client = build_discovery_client(allow_localhost, timeout)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let base = base_url.trim_end_matches('/');

    if provider == "ollama" {
        let tags_url = format!("{}/api/tags", base);
        let mut tags_req = client.get(&tags_url);
        for (name, value) in extra_headers {
            tags_req = tags_req.header(name, value);
        }
        let resp = tags_req.send().await.map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Failed to reach Ollama at {base_url}: {e}"),
            )
        })?;

        let status = resp.status();
        let raw = resp.text().await.map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Failed to read Ollama response: {e}"),
            )
        })?;

        if !status.is_success() {
            return Err((
                StatusCode::BAD_GATEWAY,
                format!(
                    "Ollama returned HTTP {status} at {base_url}: {}",
                    raw.chars().take(200).collect::<String>()
                ),
            ));
        }

        let mut models = parse_ollama_tags(&raw).map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Failed to parse Ollama tags: {e}"),
            )
        })?;

        let show_timeout = Duration::from_secs(2);
        let show_client =
            build_discovery_client(allow_localhost, show_timeout).unwrap_or(client.clone());

        for model in models.iter_mut().take(10) {
            let show_url = format!("{}/api/show", base);
            let body = serde_json::json!({ "name": model.id });
            let mut show_req = show_client.post(&show_url);
            for (name, value) in extra_headers {
                show_req = show_req.header(name, value);
            }
            if let Ok(resp) = show_req.json(&body).send().await {
                if resp.status().is_success() {
                    if let Ok(raw) = resp.text().await {
                        if let Some(ctx) = parse_ollama_show_context_window(&raw) {
                            model.context_window = Some(ctx);
                        }
                    }
                }
            }
        }

        Ok(LocalDiscoveryResult {
            provider: "ollama".to_string(),
            base_url: base_url.to_string(),
            models,
            tokenizer_supported: false,
            tokenizer_endpoint: None,
        })
    } else {
        let models_url = if base.ends_with("/v1") {
            format!("{}/models", base)
        } else {
            format!("{}/v1/models", base)
        };

        let mut req = client.get(&models_url);
        // Extra headers come from a saved instance and are already filtered
        // of reserved names (see proxy::headers_json_to_vec), so they can
        // never carry a competing Authorization. Order alone would not
        // protect it: reqwest's RequestBuilder::header() appends.
        for (name, value) in extra_headers {
            req = req.header(name, value);
        }
        if let Some(key) = api_key {
            req = req.header("Authorization", format!("Bearer {key}"));
        }

        let resp = req.send().await.map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Failed to reach {provider} at {base_url}: {e}"),
            )
        })?;

        let status = resp.status();
        let raw = resp.text().await.map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Failed to read response: {e}"),
            )
        })?;

        if !status.is_success() {
            return Err((
                StatusCode::BAD_GATEWAY,
                format!(
                    "{provider} returned HTTP {status} at {base_url}: {}",
                    raw.chars().take(200).collect::<String>()
                ),
            ));
        }

        let models = parse_openai_models(provider, &raw).map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                format!("Failed to parse models: {e}"),
            )
        })?;

        let (tokenizer_supported, tokenizer_endpoint) = probe_tokenizer_endpoint(
            base,
            provider,
            api_key,
            &models,
            allow_localhost,
            extra_headers,
        )
        .await;

        Ok(LocalDiscoveryResult {
            provider: provider.to_string(),
            base_url: base_url.to_string(),
            models,
            tokenizer_supported,
            tokenizer_endpoint,
        })
    }
}

async fn probe_tokenizer_endpoint(
    base: &str,
    provider: &str,
    api_key: Option<&str>,
    models: &[DiscoveredModel],
    allow_localhost: bool,
    extra_headers: &[(String, String)],
) -> (bool, Option<String>) {
    if provider != "vllm"
        && provider != "llamacpp"
        && provider != "lmstudio"
        && provider != "openai-compatible"
    {
        return (false, None);
    }

    if models.is_empty() {
        return (false, None);
    }

    let model_id = &models[0].id;
    let tokenize_url = hyperinfer_core::ProviderTokenizer::resolve_tokenize_url(
        base,
        hyperinfer_core::TokenizerProtocol::Auto,
        model_id,
    );

    let probe_timeout = Duration::from_secs(2);
    let probe_client = match build_discovery_client(allow_localhost, probe_timeout) {
        Ok(c) => c,
        Err(_) => return (false, None),
    };

    // llama.cpp uses {"content": "..."} while others use {"model": "...", "prompt": "..."}
    let primary_body = if provider == "llamacpp" {
        serde_json::json!({ "content": "Hello world" })
    } else {
        serde_json::json!({ "model": model_id, "prompt": "Hello world" })
    };
    let fallback_body = serde_json::json!({ "content": "Hello world" });

    let mut req = probe_client.post(&tokenize_url).json(&primary_body);
    for (name, value) in extra_headers {
        req = req.header(name, value);
    }
    if let Some(key) = api_key {
        req = req.header("Authorization", format!("Bearer {key}"));
    }

    if let Ok(resp) = req.send().await {
        let status = resp.status();
        if status.is_success() {
            if let Ok(body) = resp.text().await {
                if tokenizer_response_valid(&body) {
                    return (true, Some(tokenize_url));
                }
            }
        } else if status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY {
            // Retry with {"content": "..."} body
            let mut req2 = probe_client.post(&tokenize_url).json(&fallback_body);
            for (name, value) in extra_headers {
                req2 = req2.header(name, value);
            }
            if let Some(key) = api_key {
                req2 = req2.header("Authorization", format!("Bearer {key}"));
            }
            if let Ok(resp2) = req2.send().await {
                if resp2.status().is_success() {
                    if let Ok(body) = resp2.text().await {
                        if tokenizer_response_valid(&body) {
                            return (true, Some(tokenize_url));
                        }
                    }
                }
            }
        }
    }

    (false, None)
}

fn tokenizer_response_valid(body: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(val) => {
            // Check for numeric "count" field
            if let Some(count) = val.get("count") {
                if count.is_i64() || count.is_u64() || count.is_f64() {
                    return true;
                }
            }
            // Check for array "tokens" field
            if let Some(tokens) = val.get("tokens") {
                if tokens.is_array() {
                    return true;
                }
            }
            false
        }
        Err(_) => false,
    }
}
