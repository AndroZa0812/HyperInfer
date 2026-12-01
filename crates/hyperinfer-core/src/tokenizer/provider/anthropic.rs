use crate::tokenizer::{TokenCountInput, TokenCountResult, TokenizerSource};

pub async fn tokenize_anthropic(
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
        crate::tokenizer::TokenizerProtocol::Anthropic,
        &model,
    );

    let (system, messages) = match input {
        TokenCountInput::Prompt { text, .. } => (
            None,
            serde_json::json!([{
                "role": "user",
                "content": text
            }]),
        ),
        TokenCountInput::Messages { messages, .. } => {
            let mut system_parts = Vec::new();
            let mut arr = Vec::new();
            for msg in messages {
                if msg.role == crate::types::MessageRole::System {
                    system_parts.push(TokenCountInput::extract_message_text(msg));
                } else {
                    let role = match msg.role {
                        crate::types::MessageRole::User => "user",
                        crate::types::MessageRole::Assistant => "assistant",
                        crate::types::MessageRole::Tool => "tool",
                        crate::types::MessageRole::System => unreachable!(),
                    };
                    arr.push(serde_json::json!({
                        "role": role,
                        "content": TokenCountInput::extract_message_text(msg)
                    }));
                }
            }
            let system = if system_parts.is_empty() {
                None
            } else {
                Some(system_parts.join("\n\n"))
            };
            (system, serde_json::Value::Array(arr))
        }
    };

    let mut body_obj = serde_json::json!({
        "model": model,
        "messages": messages
    });
    if let Some(sys) = system {
        body_obj["system"] = serde_json::Value::String(sys);
    }

    let body_str = serde_json::to_string(&body_obj).map_err(|e| format!("serialize: {e}"))?;
    let mut req = client.post(&url).body(body_str);
    req = req.header("Content-Type", "application/json");
    req = req.header("anthropic-version", "2023-06-01");
    if let Some(key) = api_key {
        req = req.header("x-api-key", key);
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

    let count = parsed
        .get("input_tokens")
        .and_then(|c| c.as_u64())
        .unwrap_or(0) as usize;

    Ok(TokenCountResult {
        count,
        source: TokenizerSource::Provider,
        max_model_len: None,
        cached: false,
    })
}
