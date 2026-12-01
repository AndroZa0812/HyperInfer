use crate::tokenizer::{TokenCountInput, TokenCountResult, TokenizerSource};

pub async fn tokenize_vllm(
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
        crate::tokenizer::TokenizerProtocol::Vllm,
        &model,
    );

    let body = match input {
        TokenCountInput::Prompt { text, .. } => serde_json::json!({
            "model": model,
            "prompt": text
        }),
        TokenCountInput::Messages { messages, .. } => {
            let mut arr = Vec::new();
            for msg in messages {
                let role = match msg.role {
                    crate::types::MessageRole::System => "system",
                    crate::types::MessageRole::User => "user",
                    crate::types::MessageRole::Assistant => "assistant",
                    crate::types::MessageRole::Tool => "tool",
                };
                arr.push(serde_json::json!({
                    "role": role,
                    "content": TokenCountInput::extract_message_text(msg)
                }));
            }
            serde_json::json!({
                "model": model,
                "messages": arr
            })
        }
    };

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

    let count = parsed.get("count").and_then(|c| c.as_u64()).unwrap_or(0) as usize;

    let max_model_len = parsed
        .get("max_model_len")
        .and_then(|m| m.as_u64())
        .map(|m| m as usize);

    Ok(TokenCountResult {
        count,
        source: TokenizerSource::Provider,
        max_model_len,
        cached: false,
    })
}
