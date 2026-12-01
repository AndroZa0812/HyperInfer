use crate::tokenizer::{TokenCountInput, TokenCountResult, TokenizerSource};

pub async fn tokenize_llamacpp(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: &Option<String>,
    input: &TokenCountInput,
) -> Result<TokenCountResult, String> {
    let model = match input {
        TokenCountInput::Prompt { model, .. } => model.clone(),
        TokenCountInput::Messages { model, .. } => model.clone(),
    };

    let url = crate::tokenizer::ProviderTokenizer::resolve_tokenize_url(
        endpoint,
        crate::tokenizer::TokenizerProtocol::LlamaCpp,
        &model,
    );

    let text = match input {
        TokenCountInput::Prompt { text, .. } => text.clone(),
        TokenCountInput::Messages { messages, .. } => {
            let mut parts = Vec::new();
            for msg in messages {
                parts.push(TokenCountInput::extract_message_text(msg));
            }
            parts.join("\n")
        }
    };

    let body = serde_json::json!({
        "content": text
    });

    let body_str = serde_json::to_string(&body).map_err(|e| format!("serialize: {e}"))?;
    let mut req = client.post(&url).body(body_str);
    req = req.header("Content-Type", "application/json");
    if let Some(key) = api_key {
        req = req.header("Authorization", format!("Bearer {}", key));
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {}", e))?;

    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("Failed to read response: {}", e))?;

    if !status.is_success() {
        return Err(format!("HTTP {}: {}", status, body));
    }

    let parsed: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("Failed to parse JSON: {}", e))?;

    let tokens = parsed
        .get("tokens")
        .and_then(|t| t.as_array())
        .map(|arr| arr.len())
        .unwrap_or(0);

    Ok(TokenCountResult {
        count: tokens,
        source: TokenizerSource::Provider,
        max_model_len: None,
        cached: false,
    })
}
