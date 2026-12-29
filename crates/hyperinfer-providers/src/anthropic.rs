use super::provider_trait::LlmProvider;
use super::reserved_headers::is_universally_reserved_header;
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use hyperinfer_core::{
    ChatChunk, ChatMessage, ChatRequest, ChatResponse, Choice, HyperInferError, MessageRole,
    ReasoningEffort, ToolCall, Usage,
};
use reqwest::Client;
use std::pin::Pin;

pub struct AnthropicProvider {
    http_client: Client,
    base_url: String,
    extra_headers: Vec<(String, String)>,
}

pub(crate) fn build_anthropic_request_body(
    request: &ChatRequest,
    stream: bool,
) -> (
    Option<String>,
    Vec<serde_json::Value>,
    serde_json::Map<String, serde_json::Value>,
) {
    let prompt_caching = request.prompt_caching == Some(true);

    let system_messages: Vec<_> = request
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::System)
        .map(|m| m.content.as_str())
        .collect();

    let system = if system_messages.is_empty() {
        None
    } else {
        Some(system_messages.join("\n"))
    };

    let mut messages: Vec<serde_json::Value> = Vec::new();
    let non_system: Vec<&ChatMessage> = request
        .messages
        .iter()
        .filter(|m| m.role != MessageRole::System)
        .collect();

    let mut i = 0;
    while i < non_system.len() {
        let m = non_system[i];
        match m.role {
            MessageRole::Tool => {
                // Coalesce consecutive tool results into a single `user` message with `tool_result` blocks.
                let mut blocks = Vec::new();
                while i < non_system.len() && non_system[i].role == MessageRole::Tool {
                    let tm = non_system[i];
                    blocks.push(serde_json::json!({
                        "type": "tool_result",
                        "tool_use_id": tm.tool_call_id.clone().unwrap_or_default(),
                        "content": tm.content,
                    }));
                    i += 1;
                }
                messages.push(serde_json::json!({
                    "role": "user",
                    "content": blocks,
                }));
            }
            MessageRole::Assistant => {
                if let Some(ref calls) = m.tool_calls {
                    let mut blocks = Vec::new();
                    if !m.content.is_empty() {
                        blocks.push(serde_json::json!({
                            "type": "text",
                            "text": m.content,
                        }));
                    }
                    for tc in calls {
                        let input: serde_json::Value = serde_json::from_str(&tc.arguments)
                            .unwrap_or_else(|_| serde_json::json!({}));
                        blocks.push(serde_json::json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.name,
                            "input": input,
                        }));
                    }
                    messages.push(serde_json::json!({
                        "role": "assistant",
                        "content": blocks,
                    }));
                } else {
                    messages.push(serde_json::json!({
                        "role": "assistant",
                        "content": m.content,
                    }));
                }
                i += 1;
            }
            _ => {
                if let Some(ref parts) = m.content_parts {
                    if !parts.is_empty() {
                        let blocks: Vec<serde_json::Value> = parts
                            .iter()
                            .map(|p| match p {
                                hyperinfer_core::ContentPart::Text { text } => {
                                    serde_json::json!({ "type": "text", "text": text })
                                }
                                hyperinfer_core::ContentPart::ImageUrl { image_url } => {
                                    if let Some((media_type, data)) =
                                        crate::parse_data_url(&image_url.url)
                                    {
                                        serde_json::json!({
                                            "type": "image",
                                            "source": {
                                                "type": "base64",
                                                "media_type": media_type,
                                                "data": data
                                            }
                                        })
                                    } else {
                                        serde_json::json!({
                                            "type": "image",
                                            "source": {
                                                "type": "url",
                                                "url": image_url.url
                                            }
                                        })
                                    }
                                }
                            })
                            .collect();
                        messages.push(serde_json::json!({
                            "role": "user",
                            "content": blocks,
                        }));
                    } else {
                        messages.push(serde_json::json!({
                            "role": "user",
                            "content": m.content,
                        }));
                    }
                } else {
                    messages.push(serde_json::json!({
                        "role": "user",
                        "content": m.content,
                    }));
                }
                i += 1;
            }
        }
    }

    // Prompt caching: attach cache_control to last content block of last non-system message
    if prompt_caching {
        if let Some(last_msg) = messages.last_mut() {
            if let Some(content) = last_msg.get_mut("content") {
                if content.is_string() {
                    let text = content.as_str().unwrap().to_string();
                    *content = serde_json::json!([{
                        "type": "text",
                        "text": text,
                        "cache_control": {"type": "ephemeral"}
                    }]);
                } else if let Some(arr) = content.as_array_mut() {
                    if let Some(last_block) = arr.last_mut() {
                        last_block["cache_control"] = serde_json::json!({"type": "ephemeral"});
                    }
                }
            }
        }
    }

    let mut body = serde_json::Map::new();
    body.insert("model".to_string(), serde_json::json!(request.model));
    body.insert("messages".to_string(), serde_json::json!(messages));
    body.insert(
        "max_tokens".to_string(),
        serde_json::json!(request.max_tokens.unwrap_or(1024)),
    );

    if stream {
        body.insert("stream".to_string(), serde_json::json!(true));
    }

    // Prompt caching: emit cache_control breakpoints on system and last tool
    if prompt_caching {
        // System prompt as content block with cache_control
        if let Some(s) = &system {
            body.insert(
                "system".to_string(),
                serde_json::json!([{
                    "type": "text",
                    "text": s,
                    "cache_control": {"type": "ephemeral"}
                }]),
            );
        }

        // Tools: attach cache_control to last tool definition
        if let Some(tools) = &request.tools {
            if !tools.is_empty() {
                let anthropic_tools: Vec<serde_json::Value> = tools
                    .iter()
                    .enumerate()
                    .map(|(idx, t)| {
                        let is_last = idx == tools.len() - 1;
                        if is_last {
                            serde_json::json!({
                                "name": t.name,
                                "description": t.description,
                                "input_schema": t.parameters,
                                "cache_control": {"type": "ephemeral"}
                            })
                        } else {
                            serde_json::json!({
                                "name": t.name,
                                "description": t.description,
                                "input_schema": t.parameters,
                            })
                        }
                    })
                    .collect();
                body.insert("tools".to_string(), serde_json::json!(anthropic_tools));
            }
        }
    } else {
        // Original behavior without prompt caching
        if let Some(s) = &system {
            body.insert("system".to_string(), serde_json::json!(s));
        }
        if let Some(tools) = &request.tools {
            if !tools.is_empty() {
                let anthropic_tools: Vec<serde_json::Value> = tools
                    .iter()
                    .map(|t| {
                        serde_json::json!({
                            "name": t.name,
                            "description": t.description,
                            "input_schema": t.parameters,
                        })
                    })
                    .collect();
                body.insert("tools".to_string(), serde_json::json!(anthropic_tools));
            }
        }
    }

    let thinking_enabled = matches!(request.thinking_budget, Some(budget) if budget > 0);

    if let Some(t) = request.temperature {
        if !thinking_enabled {
            body.insert("temperature".to_string(), serde_json::json!(t));
        }
    }

    if let Some(budget) = request.thinking_budget {
        if budget > 0 {
            body.insert(
                "thinking".to_string(),
                serde_json::json!({
                    "type": "enabled",
                    "budget_tokens": budget,
                }),
            );
            let current_max_tokens = body
                .get("max_tokens")
                .and_then(|v| v.as_u64())
                .unwrap_or(1024);
            if current_max_tokens <= budget as u64 {
                body.insert(
                    "max_tokens".to_string(),
                    serde_json::json!(budget.saturating_add(1024)),
                );
            }
        }
    }

    if let Some(effort) = request.reasoning_effort {
        let effort_str = match effort {
            ReasoningEffort::Minimal => "low",
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::XHigh => "xhigh",
            ReasoningEffort::Max => "max",
        };
        body.insert(
            "output_config".to_string(),
            serde_json::json!({ "effort": effort_str }),
        );
    }

    if let Some(stop) = &request.stop {
        body.insert("stop_sequences".to_string(), serde_json::json!(stop));
    }

    // Translate OpenAI-style tool_choice to Anthropic format
    if let Some(ref tool_choice) = request.tool_choice {
        let anthropic_tool_choice = if tool_choice == &serde_json::json!("none") {
            serde_json::json!({ "type": "none" })
        } else if tool_choice == &serde_json::json!("auto") {
            serde_json::json!({ "type": "auto" })
        } else if tool_choice == &serde_json::json!("required") {
            serde_json::json!({ "type": "any" })
        } else if let Some(obj) = tool_choice.as_object() {
            if obj.get("type") == Some(&serde_json::json!("function")) {
                if let Some(name) = obj.get("function").and_then(|f| f.get("name")) {
                    serde_json::json!({ "type": "tool", "name": name })
                } else {
                    serde_json::json!({ "type": "auto" })
                }
            } else {
                serde_json::json!({ "type": "auto" })
            }
        } else {
            serde_json::json!({ "type": "auto" })
        };
        body.insert("tool_choice".to_string(), anthropic_tool_choice);
    }

    (system, messages, body)
}

fn is_reserved_extra_header(name: &str) -> bool {
    // Universal reserved headers (shared across all providers)
    if is_universally_reserved_header(name) {
        return true;
    }
    // Anthropic-specific: we set these ourselves
    let lower = name.to_lowercase();
    matches!(lower.as_str(), "anthropic-version" | "x-api-key")
}

fn apply_extra_headers(
    req: reqwest::RequestBuilder,
    extra_headers: &[(String, String)],
) -> reqwest::RequestBuilder {
    let mut req = req;
    for (name, value) in extra_headers {
        req = req.header(name, value);
    }
    req
}

impl AnthropicProvider {
    pub fn new() -> Result<Self, reqwest::Error> {
        Self::with_base_url("https://api.anthropic.com")
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http_client: Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            extra_headers: Vec::new(),
        })
    }

    pub fn with_base_url_and_headers(
        base_url: impl Into<String>,
        extra_headers: Vec<(String, String)>,
    ) -> Result<Self, reqwest::Error> {
        // Filter both universal and Anthropic-specific reserved headers in one pass
        let filtered: Vec<(String, String)> = extra_headers
            .into_iter()
            .filter(|(name, _)| !is_reserved_extra_header(name))
            .collect();
        Ok(Self {
            http_client: Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            extra_headers: filtered,
        })
    }

    pub fn extra_headers(&self) -> &[(String, String)] {
        &self.extra_headers
    }
}

// Clone is required by LlmProvider supertrait. The HTTP client is cheap to clone.
impl Clone for AnthropicProvider {
    fn clone(&self) -> Self {
        Self {
            http_client: self.http_client.clone(),
            base_url: self.base_url.clone(),
            extra_headers: self.extra_headers.clone(),
        }
    }
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn name(&self) -> &str {
        "anthropic"
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn list_models(
        &self,
        api_key: &str,
    ) -> Result<Vec<hyperinfer_core::DiscoveredModel>, HyperInferError> {
        let url = format!("{}/v1/models", self.base_url.trim_end_matches('/'));
        let req = self
            .http_client
            .get(&url)
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01");
        let resp = apply_extra_headers(req, &self.extra_headers).send().await?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let message = resp.text().await.unwrap_or_default();
            return Err(HyperInferError::ApiError { status, message });
        }

        let body: serde_json::Value = resp.json().await?;

        let mut models = Vec::new();
        if let Some(arr) = body.get("data").and_then(|d| d.as_array()) {
            for item in arr {
                let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let display_name = item
                    .get("display_name")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                models.push(hyperinfer_core::DiscoveredModel {
                    id: id.to_string(),
                    provider: "anthropic".to_string(),
                    display_name,
                    context_window: None,
                    pricing: None,
                    modality: Default::default(),
                });
            }
        }
        Ok(models)
    }

    async fn chat(
        &self,
        request: &ChatRequest,
        api_key: &str,
    ) -> Result<ChatResponse, HyperInferError> {
        let url = format!("{}/v1/messages", self.base_url);

        let (_system, _messages, body) = build_anthropic_request_body(request, false);
        let body = serde_json::Value::Object(body);

        let req = self
            .http_client
            .post(&url)
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
            .header("Content-Type", "application/json")
            .json(&body);
        let response = apply_extra_headers(req, &self.extra_headers).send().await?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(HyperInferError::ApiError {
                status: status.as_u16(),
                message: error_text,
            });
        }

        #[derive(serde::Deserialize)]
        struct AnthropicResponse {
            id: String,
            content: Vec<ContentBlock>,
            usage: AnthropicUsageDetail,
            stop_reason: Option<String>,
        }

        #[derive(serde::Deserialize)]
        struct ContentBlock {
            #[serde(default, rename = "type")]
            block_type: String,
            text: Option<String>,
            id: Option<String>,
            name: Option<String>,
            input: Option<serde_json::Value>,
        }

        #[derive(serde::Deserialize)]
        struct AnthropicUsageDetail {
            input_tokens: u32,
            output_tokens: u32,
            #[serde(default)]
            cache_read_input_tokens: Option<u32>,
            #[serde(default)]
            cache_creation_input_tokens: Option<u32>,
        }

        let data: AnthropicResponse = response.json().await?;

        let mut text_parts = Vec::new();
        let mut tool_calls = Vec::new();
        for b in data.content {
            if b.block_type == "tool_use" {
                if let (Some(id), Some(name)) = (b.id, b.name) {
                    let arguments = b
                        .input
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "{}".to_string());
                    tool_calls.push(ToolCall {
                        id,
                        name,
                        arguments,
                    });
                }
            } else if let Some(text) = b.text {
                text_parts.push(text);
            }
        }

        let content = text_parts.join("\n");

        Ok(ChatResponse {
            id: data.id,
            model: request.model.clone(),
            choices: vec![Choice {
                index: 0,
                message: ChatMessage {
                    role: MessageRole::Assistant,
                    content,
                    tool_calls: if tool_calls.is_empty() {
                        None
                    } else {
                        Some(tool_calls)
                    },
                    tool_call_id: None,
                    name: None,
                    content_parts: None,
                },
                finish_reason: data.stop_reason,
            }],
            usage: Usage {
                input_tokens: data.usage.input_tokens,
                output_tokens: data.usage.output_tokens,
                cache_read_tokens: data.usage.cache_read_input_tokens,
                cache_creation_tokens: data.usage.cache_creation_input_tokens,
            },
        })
    }

    fn stream(
        &self,
        request: &ChatRequest,
        api_key: &str,
    ) -> Pin<Box<dyn Stream<Item = Result<ChatChunk, HyperInferError>> + Send + 'static>> {
        let url = format!("{}/v1/messages", self.base_url);
        let client = self.http_client.clone();
        let model = request.model.clone();
        let api_key = api_key.to_string();
        let extra_headers = self.extra_headers.clone();

        let (_system, _messages, mut body) = build_anthropic_request_body(request, true);
        body.insert("stream".to_string(), serde_json::json!(true));
        let body = serde_json::Value::Object(body);

        let stream = async_stream::try_stream! {
            let req = client
                .post(&url)
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .header("Content-Type", "application/json")
                .json(&body);
            let response = apply_extra_headers(req, &extra_headers).send().await?;

            if !response.status().is_success() {
                let status = response.status();
                let error_text = response.text().await.unwrap_or_default();
                Err(HyperInferError::ApiError {
                    status: status.as_u16(),
                    message: error_text,
                })?;
                return;
            }

            let mut byte_stream = response.bytes_stream();
            let mut raw_buf: Vec<u8> = Vec::new();
            let mut stream_id = String::new();
            let mut cached_input_tokens: u32 = 0;
            let mut stream_cache_read_tokens: Option<u32> = None;
            let mut stream_cache_creation_tokens: Option<u32> = None;

            while let Some(bytes) = byte_stream.next().await {
                let bytes = bytes?;
                raw_buf.extend_from_slice(&bytes);

                let mut lines = Vec::new();
                super::drain_lines(&mut raw_buf, &mut lines);

                for line in lines {
                    if line.is_empty() || line.starts_with(':') {
                        continue;
                    }
                    let data = if let Some(d) = line.strip_prefix("data: ") { d.to_owned() } else { continue };

                    #[derive(serde::Deserialize)]
                    struct AnthropicEvent {
                        #[serde(rename = "type")]
                        event_type: String,
                        message: Option<AnthropicMessage>,
                        delta: Option<AnthropicDelta>,
                        usage: Option<AnthropicStreamUsage>,
                    }
                    #[derive(serde::Deserialize)]
                    struct AnthropicMessage {
                        id: String,
                        usage: Option<AnthropicStreamUsage>,
                    }
                    #[derive(serde::Deserialize)]
                    struct AnthropicDelta {
                        #[serde(rename = "type")]
                        delta_type: String,
                        #[serde(default)]
                        text: String,
                        stop_reason: Option<String>,
                    }
                    #[derive(serde::Deserialize)]
                    struct AnthropicStreamUsage {
                        input_tokens: Option<u32>,
                        output_tokens: Option<u32>,
                        #[serde(default)]
                        cache_read_input_tokens: Option<u32>,
                        #[serde(default)]
                        cache_creation_input_tokens: Option<u32>,
                    }
                    #[derive(serde::Deserialize)]
                    struct AnthropicStreamError {
                        error: AnthropicErrorDetail,
                    }
                    #[derive(serde::Deserialize)]
                    struct AnthropicErrorDetail {
                        message: String,
                    }

                    match serde_json::from_str::<AnthropicEvent>(&data) {
                        Ok(event) => match event.event_type.as_str() {
                            "error" => {
                                let msg = serde_json::from_str::<AnthropicStreamError>(&data)
                                    .map(|e| e.error.message)
                                    .unwrap_or_else(|_| data.clone());
                                Err(HyperInferError::StreamParse {
                                    message: msg,
                                    raw: data.clone(),
                                })?;
                                return;
                            }
                            "message_start" => {
                                if let Some(msg) = event.message {
                                    stream_id = msg.id;
                                    if let Some(u) = msg.usage {
                                        cached_input_tokens = u.input_tokens.unwrap_or(0);
                                        stream_cache_read_tokens = u.cache_read_input_tokens;
                                        stream_cache_creation_tokens = u.cache_creation_input_tokens;
                                    }
                                }
                            }
                            "content_block_delta" => {
                                if let Some(delta) = event.delta {
                                    if delta.delta_type == "text_delta" {
                                        yield ChatChunk {
                                            id: stream_id.clone(),
                                            model: model.clone(),
                                            delta: delta.text,
                                            finish_reason: None,
                                            usage: None,
                                            tool_calls: None,
                                        };
                                    }
                                }
                            }
                            "message_delta" => {
                                let finish_reason = event.delta
                                    .as_ref()
                                    .and_then(|d| d.stop_reason.clone());
                                let usage = event.usage.map(|u| Usage {
                                    input_tokens: cached_input_tokens,
                                    output_tokens: u.output_tokens.unwrap_or(0),
                                    cache_read_tokens: u
                                        .cache_read_input_tokens
                                        .or(stream_cache_read_tokens),
                                    cache_creation_tokens: u
                                        .cache_creation_input_tokens
                                        .or(stream_cache_creation_tokens),
                                });
                                yield ChatChunk {
                                    id: stream_id.clone(),
                                    model: model.clone(),
                                    delta: String::new(),
                                    finish_reason,
                                    usage,
                                    tool_calls: None,
                                };
                            }
                            "message_stop" => return,
                            _ => {}
                        },
                        Err(parse_err) => {
                            Err(HyperInferError::StreamParse {
                                message: parse_err.to_string(),
                                raw: data.clone(),
                            })?;
                            return;
                        }
                    }
                }
            }
        };

        Box::pin(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperinfer_core::ToolDefinition;

    #[test]
    fn test_anthropic_provider_name() {
        let provider = AnthropicProvider::new().unwrap();
        assert_eq!(provider.name(), "anthropic");
    }

    #[test]
    fn test_anthropic_provider_base_url() {
        let provider = AnthropicProvider::new().unwrap();
        assert_eq!(provider.base_url(), "https://api.anthropic.com");
    }

    #[test]
    fn test_anthropic_provider_supports_streaming() {
        let provider = AnthropicProvider::new().unwrap();
        assert!(provider.supports_streaming());
    }

    #[test]
    fn test_anthropic_provider_with_extra_headers() {
        let provider = AnthropicProvider::with_base_url_and_headers(
            "https://gateway.example.com/anthropic",
            vec![("x-gateway-session".to_string(), "ses_test123".to_string())],
        )
        .unwrap();

        assert_eq!(provider.name(), "anthropic");
        assert_eq!(provider.base_url(), "https://gateway.example.com/anthropic");
        let headers = provider.extra_headers();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "x-gateway-session");
        assert_eq!(headers[0].1, "ses_test123");
    }

    #[test]
    fn test_anthropic_provider_drops_reserved_extra_headers() {
        let provider = AnthropicProvider::with_base_url_and_headers(
            "https://example.com",
            vec![
                ("Authorization".to_string(), "Bearer stolen".to_string()),
                ("host".to_string(), "evil.example.com".to_string()),
                ("anthropic-version".to_string(), "2020-01-01".to_string()),
                ("x-api-key".to_string(), "sk-stolen".to_string()),
                ("X-API-KEY".to_string(), "sk-stolen-2".to_string()),
                (
                    "anthropic-beta".to_string(),
                    "prompt-caching-2024".to_string(),
                ),
                ("x-gateway-session".to_string(), "ses_ok".to_string()),
            ],
        )
        .unwrap();
        let headers = provider.extra_headers();
        // x-api-key (both cases) and anthropic-version dropped; anthropic-beta passes through
        assert_eq!(headers.len(), 2);
        let names: Vec<&str> = headers.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"x-gateway-session"));
        assert!(names.contains(&"anthropic-beta"));
        assert!(!names.contains(&"x-api-key"));
        assert!(!names.contains(&"X-API-KEY"));
    }

    #[test]
    fn test_anthropic_provider_default_constructors_have_no_extra_headers() {
        let plain = AnthropicProvider::with_base_url("https://api.anthropic.com").unwrap();
        assert!(plain.extra_headers().is_empty());

        let new = AnthropicProvider::new().unwrap();
        assert!(new.extra_headers().is_empty());
    }

    #[test]
    fn test_anthropic_tool_request_translation() {
        let req = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![
                ChatMessage::system("You are a coding assistant."),
                ChatMessage::user("Read Cargo.toml"),
                ChatMessage::assistant_with_tools(
                    "Checking file",
                    vec![ToolCall {
                        id: "toolu_01".to_string(),
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"Cargo.toml"}"#.to_string(),
                    }],
                ),
                ChatMessage::tool_result("toolu_01", "read_file", "[workspace]"),
            ],
            tools: Some(vec![ToolDefinition {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" } }
                }),
            }]),
            ..Default::default()
        };

        let (_system, messages, body) = build_anthropic_request_body(&req, false);
        assert_eq!(body["system"], "You are a coding assistant.");
        assert_eq!(body["tools"][0]["name"], "read_file");
        assert!(body["tools"][0].get("input_schema").is_some());
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"][1]["type"], "tool_use");
        assert_eq!(messages[1]["content"][1]["id"], "toolu_01");
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[2]["content"][0]["type"], "tool_result");
        assert_eq!(messages[2]["content"][0]["tool_use_id"], "toolu_01");
    }

    #[test]
    fn test_anthropic_tool_choice_translation() {
        let req_auto = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            tool_choice: Some(serde_json::json!("auto")),
            ..Default::default()
        };
        let (_s, _m, body_auto) = build_anthropic_request_body(&req_auto, false);
        assert_eq!(body_auto["tool_choice"]["type"], "auto");

        let req_required = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            tool_choice: Some(serde_json::json!("required")),
            ..Default::default()
        };
        let (_s, _m, body_required) = build_anthropic_request_body(&req_required, false);
        assert_eq!(body_required["tool_choice"]["type"], "any");

        let req_specific = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            tool_choice: Some(
                serde_json::json!({"type": "function", "function": {"name": "read_file"}}),
            ),
            ..Default::default()
        };
        let (_s, _m, body_specific) = build_anthropic_request_body(&req_specific, false);
        assert_eq!(body_specific["tool_choice"]["type"], "tool");
        assert_eq!(body_specific["tool_choice"]["name"], "read_file");

        let req_none = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            tool_choice: Some(serde_json::json!("none")),
            ..Default::default()
        };
        let (_s, _m, body_none) = build_anthropic_request_body(&req_none, false);
        assert_eq!(body_none["tool_choice"]["type"], "none");
    }

    #[test]
    fn test_anthropic_multimodal_content_parts() {
        let req = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![ChatMessage {
                role: MessageRole::User,
                content: "".to_string(),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                content_parts: Some(vec![
                    hyperinfer_core::ContentPart::Text {
                        text: "Describe this:".to_string(),
                    },
                    hyperinfer_core::ContentPart::ImageUrl {
                        image_url: hyperinfer_core::ImageUrl {
                            url: "https://example.com/img.png".to_string(),
                            detail: None,
                        },
                    },
                ]),
            }],
            ..Default::default()
        };
        let (_s, messages, _body) = build_anthropic_request_body(&req, false);
        let content = &messages[0]["content"];
        assert!(content.is_array());
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "Describe this:");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["source"]["type"], "url");
        assert_eq!(content[1]["source"]["url"], "https://example.com/img.png");
    }

    #[test]
    fn test_anthropic_base64_image() {
        let req = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![ChatMessage {
                role: MessageRole::User,
                content: "".to_string(),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                content_parts: Some(vec![hyperinfer_core::ContentPart::ImageUrl {
                    image_url: hyperinfer_core::ImageUrl {
                        url: "data:image/png;base64,SGVsbG8=".to_string(),
                        detail: None,
                    },
                }]),
            }],
            ..Default::default()
        };
        let (_s, messages, _body) = build_anthropic_request_body(&req, false);
        let content = &messages[0]["content"];
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["type"], "base64");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert_eq!(content[0]["source"]["data"], "SGVsbG8=");
    }

    #[test]
    fn test_anthropic_prompt_caching_enabled() {
        let req = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![
                ChatMessage::system("You are a coding assistant."),
                ChatMessage::user("Read Cargo.toml"),
            ],
            tools: Some(vec![
                ToolDefinition {
                    name: "read_file".to_string(),
                    description: "Read a file".to_string(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" } }
                    }),
                },
                ToolDefinition {
                    name: "write_file".to_string(),
                    description: "Write a file".to_string(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" } }
                    }),
                },
            ]),
            prompt_caching: Some(true),
            ..Default::default()
        };

        let (_system, _messages, body) = build_anthropic_request_body(&req, false);

        // System should be a content block array with cache_control
        let system = &body["system"];
        assert!(system.is_array());
        assert_eq!(system[0]["type"], "text");
        assert_eq!(system[0]["text"], "You are a coding assistant.");
        assert_eq!(system[0]["cache_control"]["type"], "ephemeral");

        // Last tool should have cache_control
        assert_eq!(body["tools"][0].get("cache_control"), None);
        assert_eq!(body["tools"][1]["cache_control"]["type"], "ephemeral");

        // Last message content should have cache_control
        let last_msg = &body["messages"][0];
        let content = &last_msg["content"];
        assert!(content.is_array());
        assert_eq!(content[0]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn test_anthropic_prompt_caching_disabled() {
        let req = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![
                ChatMessage::system("You are a coding assistant."),
                ChatMessage::user("Read Cargo.toml"),
            ],
            tools: Some(vec![ToolDefinition {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": { "path": { "type": "string" } }
                }),
            }]),
            prompt_caching: None,
            ..Default::default()
        };

        let (_system, _messages, body) = build_anthropic_request_body(&req, false);

        // System should be a plain string
        assert_eq!(body["system"], "You are a coding assistant.");

        // No cache_control on tools
        assert_eq!(body["tools"][0].get("cache_control"), None);

        // No cache_control on message content
        let last_msg = &body["messages"][0];
        assert_eq!(last_msg["content"], "Read Cargo.toml");
    }

    #[test]
    fn test_anthropic_no_thinking_or_output_config_when_none() {
        let req = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            temperature: Some(0.7),
            reasoning_effort: None,
            thinking_budget: None,
            ..Default::default()
        };

        let (_s, _m, body) = build_anthropic_request_body(&req, false);

        assert_eq!(body.get("thinking"), None);
        assert_eq!(body.get("output_config"), None);
        assert_eq!(body["temperature"], 0.7);
    }

    #[test]
    fn test_anthropic_reasoning_effort_and_thinking_budget() {
        let req = ChatRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            temperature: Some(0.7),
            max_tokens: Some(1024),
            reasoning_effort: Some(ReasoningEffort::High),
            thinking_budget: Some(2048),
            ..Default::default()
        };

        let (_s, _m, body) = build_anthropic_request_body(&req, false);

        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["thinking"]["budget_tokens"], 2048);
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["max_tokens"], 3072);
        assert_eq!(body.get("temperature"), None);
    }
}
