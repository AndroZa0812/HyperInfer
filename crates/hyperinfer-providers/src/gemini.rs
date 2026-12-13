use super::provider_trait::LlmProvider;
use super::reserved_headers::{filter_universally_reserved, is_universally_reserved_header};
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use hyperinfer_core::{
    ChatChunk, ChatMessage, ChatRequest, ChatResponse, Choice, HyperInferError, MessageRole,
    ToolCall, Usage,
};
use reqwest::Client;
use std::pin::Pin;

/// Google Gemini provider (`generativelanguage.googleapis.com`).
pub struct GeminiProvider {
    http_client: Client,
    name: String,
    base_url: String,
    /// When true, uses the Cloud Code / Antigravity `/v1internal:generateContent`
    /// envelope and Bearer OAuth header conventions.
    antigravity_mode: bool,
    extra_headers: Vec<(String, String)>,
}

fn is_reserved_extra_header(name: &str) -> bool {
    // Universal reserved headers (shared across all providers)
    if is_universally_reserved_header(name) {
        return true;
    }
    // Gemini-specific: we set these ourselves
    let lower = name.to_lowercase();
    matches!(lower.as_str(), "x-goog-api-key")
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

impl GeminiProvider {
    pub fn new() -> Result<Self, reqwest::Error> {
        Self::with_base_url("https://generativelanguage.googleapis.com")
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http_client: Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            name: "gemini".to_string(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            antigravity_mode: false,
            extra_headers: Vec::new(),
        })
    }

    pub fn with_base_url_and_headers(
        base_url: impl Into<String>,
        extra_headers: Vec<(String, String)>,
    ) -> Result<Self, reqwest::Error> {
        // First filter universal reserved headers, then Gemini-specific ones
        let universal_filtered = filter_universally_reserved(&extra_headers);
        let filtered: Vec<(String, String)> = universal_filtered
            .into_iter()
            .filter(|(name, _)| !is_reserved_extra_header(name))
            .collect();
        Ok(Self {
            http_client: Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            name: "gemini".to_string(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            antigravity_mode: false,
            extra_headers: filtered,
        })
    }

    /// Construct the Antigravity provider (`cloudcode-pa.googleapis.com`).
    pub fn new_antigravity() -> Result<Self, reqwest::Error> {
        Self::antigravity_with_base_url("https://cloudcode-pa.googleapis.com")
    }

    pub fn antigravity_with_base_url(base_url: impl Into<String>) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http_client: Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            name: "antigravity".to_string(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            antigravity_mode: true,
            extra_headers: Vec::new(),
        })
    }

    pub fn extra_headers(&self) -> &[(String, String)] {
        &self.extra_headers
    }
}

impl Clone for GeminiProvider {
    fn clone(&self) -> Self {
        Self {
            http_client: self.http_client.clone(),
            name: self.name.clone(),
            base_url: self.base_url.clone(),
            antigravity_mode: self.antigravity_mode,
            extra_headers: self.extra_headers.clone(),
        }
    }
}

pub(crate) fn build_gemini_request_body(request: &ChatRequest) -> serde_json::Value {
    let system_messages: Vec<&str> = request
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::System)
        .map(|m| m.content.as_str())
        .collect();

    let non_system: Vec<&ChatMessage> = request
        .messages
        .iter()
        .filter(|m| m.role != MessageRole::System)
        .collect();

    let mut contents: Vec<serde_json::Value> = Vec::new();
    let mut i = 0;
    while i < non_system.len() {
        let m = non_system[i];
        match m.role {
            MessageRole::Tool => {
                let mut parts = Vec::new();
                while i < non_system.len() && non_system[i].role == MessageRole::Tool {
                    let tm = non_system[i];
                    let fn_name = tm
                        .name
                        .clone()
                        .or_else(|| tm.tool_call_id.clone())
                        .unwrap_or_else(|| "tool".to_string());
                    parts.push(serde_json::json!({
                        "functionResponse": {
                            "name": fn_name,
                            "response": {
                                "result": tm.content,
                            }
                        }
                    }));
                    i += 1;
                }
                contents.push(serde_json::json!({
                    "role": "user",
                    "parts": parts,
                }));
            }
            MessageRole::Assistant => {
                let mut parts = Vec::new();
                if !m.content.is_empty() {
                    parts.push(serde_json::json!({ "text": m.content }));
                }
                if let Some(ref calls) = m.tool_calls {
                    for tc in calls {
                        let args: serde_json::Value = serde_json::from_str(&tc.arguments)
                            .unwrap_or_else(|_| serde_json::json!({}));
                        parts.push(serde_json::json!({
                            "functionCall": {
                                "name": tc.name,
                                "args": args,
                            }
                        }));
                    }
                }
                contents.push(serde_json::json!({
                    "role": "model",
                    "parts": parts,
                }));
                i += 1;
            }
            _ => {
                if let Some(ref parts) = m.content_parts {
                    if !parts.is_empty() {
                        let gemini_parts: Vec<serde_json::Value> = parts
                            .iter()
                            .map(|p| match p {
                                hyperinfer_core::ContentPart::Text { text } => {
                                    serde_json::json!({ "text": text })
                                }
                                hyperinfer_core::ContentPart::ImageUrl { image_url } => {
                                    if let Some((media_type, data)) =
                                        crate::parse_data_url(&image_url.url)
                                    {
                                        serde_json::json!({
                                            "inline_data": {
                                                "mime_type": media_type,
                                                "data": data
                                            }
                                        })
                                    } else {
                                        serde_json::json!({
                                            "file_data": {
                                                "mime_type": crate::infer_image_mime_type(&image_url.url),
                                                "file_uri": image_url.url
                                            }
                                        })
                                    }
                                }
                            })
                            .collect();
                        contents.push(serde_json::json!({
                            "role": "user",
                            "parts": gemini_parts,
                        }));
                    } else {
                        contents.push(serde_json::json!({
                            "role": "user",
                            "parts": [{ "text": m.content }],
                        }));
                    }
                } else {
                    contents.push(serde_json::json!({
                        "role": "user",
                        "parts": [{ "text": m.content }],
                    }));
                }
                i += 1;
            }
        }
    }

    let mut body = serde_json::Map::new();
    body.insert("contents".to_string(), serde_json::json!(contents));

    if !system_messages.is_empty() {
        body.insert(
            "systemInstruction".to_string(),
            serde_json::json!({
                "parts": [{ "text": system_messages.join("\n") }]
            }),
        );
    }

    let mut gen_config = serde_json::Map::new();
    if let Some(temp) = request.temperature {
        gen_config.insert("temperature".to_string(), serde_json::json!(temp));
    }
    if let Some(max_tokens) = request.max_tokens {
        gen_config.insert("maxOutputTokens".to_string(), serde_json::json!(max_tokens));
    }
    if let Some(ref stop) = request.stop {
        gen_config.insert("stopSequences".to_string(), serde_json::json!(stop));
    }
    if !gen_config.is_empty() {
        body.insert(
            "generationConfig".to_string(),
            serde_json::Value::Object(gen_config),
        );
    }

    if let Some(ref tools) = request.tools {
        if !tools.is_empty() {
            let declarations: Vec<serde_json::Value> = tools
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    })
                })
                .collect();
            body.insert(
                "tools".to_string(),
                serde_json::json!([{ "functionDeclarations": declarations }]),
            );
        }
    }

    // Translate OpenAI-style tool_choice to Gemini toolConfig.functionCallingConfig
    if let Some(ref tool_choice) = request.tool_choice {
        let fcc = if tool_choice == &serde_json::json!("none") {
            Some(serde_json::json!({ "mode": "NONE" }))
        } else if tool_choice == &serde_json::json!("auto") {
            Some(serde_json::json!({ "mode": "AUTO" }))
        } else if tool_choice == &serde_json::json!("required") {
            Some(serde_json::json!({ "mode": "ANY" }))
        } else {
            tool_choice
                .as_object()
                .filter(|o| o.get("type") == Some(&serde_json::json!("function")))
                .and_then(|o| o.get("function"))
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .map(|name| {
                    serde_json::json!({
                        "mode": "ANY",
                        "allowedFunctionNames": [name]
                    })
                })
        };
        if let Some(function_calling_config) = fcc {
            body.insert(
                "toolConfig".to_string(),
                serde_json::json!({ "functionCallingConfig": function_calling_config }),
            );
        }
    }

    // Handle response_format: if json_object or json_schema, set responseMimeType (+ responseSchema)
    if let Some(ref response_format) = request.response_format {
        if let Some(rf_type) = response_format.get("type") {
            if rf_type == &serde_json::json!("json_object")
                || rf_type == &serde_json::json!("json_schema")
            {
                if !body.contains_key("generationConfig") {
                    body.insert("generationConfig".to_string(), serde_json::json!({}));
                }
                body["generationConfig"]["responseMimeType"] =
                    serde_json::json!("application/json");
                if let Some(schema) = response_format
                    .get("json_schema")
                    .and_then(|js| js.get("schema"))
                    .or_else(|| response_format.get("schema"))
                {
                    body["generationConfig"]["responseSchema"] = schema.clone();
                }
            }
        }
    }

    serde_json::Value::Object(body)
}

pub(crate) fn wrap_request_body(
    request: &ChatRequest,
    antigravity_mode: bool,
) -> serde_json::Value {
    let inner = build_gemini_request_body(request);
    if antigravity_mode {
        serde_json::json!({
            "model": request.model,
            "request": inner,
        })
    } else {
        inner
    }
}

#[derive(serde::Deserialize, Default)]
#[allow(non_snake_case)]
struct GeminiGenerateResponse {
    #[serde(default)]
    responseId: Option<String>,
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(default)]
    usageMetadata: Option<GeminiUsageMetadata>,
    /// Antigravity `/v1internal:generateContent` wraps the Gemini payload under `response`.
    #[serde(default)]
    response: Option<Box<GeminiGenerateResponse>>,
}

#[derive(serde::Deserialize, Default)]
#[allow(non_snake_case)]
struct GeminiCandidate {
    #[serde(default)]
    content: Option<GeminiContent>,
    #[serde(default)]
    finishReason: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct GeminiContent {
    #[serde(default)]
    parts: Vec<GeminiPart>,
}

#[derive(serde::Deserialize, Default)]
#[allow(non_snake_case)]
struct GeminiPart {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    functionCall: Option<GeminiFunctionCall>,
}

#[derive(serde::Deserialize)]
struct GeminiFunctionCall {
    #[serde(default)]
    id: Option<String>,
    name: String,
    #[serde(default)]
    args: serde_json::Value,
}

#[derive(serde::Deserialize, Default)]
#[allow(non_snake_case)]
struct GeminiUsageMetadata {
    #[serde(default)]
    promptTokenCount: u32,
    #[serde(default)]
    candidatesTokenCount: u32,
}

pub(crate) fn parse_gemini_response(
    raw_value: serde_json::Value,
    model: &str,
) -> Result<ChatResponse, HyperInferError> {
    let raw_str = raw_value.to_string();
    let mut parsed: GeminiGenerateResponse =
        serde_json::from_value(raw_value).map_err(|e| HyperInferError::StreamParse {
            message: e.to_string(),
            raw: raw_str,
        })?;
    let data = parsed.response.take().map(|b| *b).unwrap_or(parsed);

    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut finish_reason = None;

    if let Some(candidate) = data.candidates.into_iter().next() {
        finish_reason = candidate.finishReason;
        if let Some(content) = candidate.content {
            for (idx, part) in content.parts.into_iter().enumerate() {
                if let Some(fc) = part.functionCall {
                    let id = fc.id.unwrap_or_else(|| format!("call_{}_{}", fc.name, idx));
                    let arguments = if fc.args.is_null() {
                        "{}".to_string()
                    } else {
                        fc.args.to_string()
                    };
                    tool_calls.push(ToolCall {
                        id,
                        name: fc.name,
                        arguments,
                    });
                } else if let Some(t) = part.text {
                    text_parts.push(t);
                }
            }
        }
    }

    let usage = data
        .usageMetadata
        .map(|u| Usage {
            input_tokens: u.promptTokenCount,
            output_tokens: u.candidatesTokenCount,
            ..Default::default()
        })
        .unwrap_or_default();

    Ok(ChatResponse {
        id: data.responseId.unwrap_or_else(|| "gemini-resp".to_string()),
        model: model.to_string(),
        choices: vec![Choice {
            index: 0,
            message: ChatMessage {
                role: MessageRole::Assistant,
                content: text_parts.join(""),
                tool_calls: if tool_calls.is_empty() {
                    None
                } else {
                    Some(tool_calls)
                },
                tool_call_id: None,
                name: None,
                content_parts: None,
            },
            finish_reason,
        }],
        usage,
    })
}

#[async_trait]
impl LlmProvider for GeminiProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn list_models(
        &self,
        api_key: &str,
    ) -> Result<Vec<hyperinfer_core::DiscoveredModel>, HyperInferError> {
        if self.antigravity_mode {
            return Ok(Vec::new());
        }
        let url = format!("{}/v1beta/models", self.base_url.trim_end_matches('/'));
        let req = self.http_client.get(&url).header("x-goog-api-key", api_key);
        let resp = apply_extra_headers(req, &self.extra_headers).send().await?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let message = resp.text().await.unwrap_or_default();
            return Err(HyperInferError::ApiError { status, message });
        }

        let body: serde_json::Value = resp.json().await?;

        let mut models = Vec::new();
        if let Some(arr) = body.get("models").and_then(|d| d.as_array()) {
            for item in arr {
                let supports_generate = item
                    .get("supportedGenerationMethods")
                    .and_then(|m| m.as_array())
                    .map(|methods| {
                        methods
                            .iter()
                            .any(|v| v.as_str() == Some("generateContent"))
                    })
                    .unwrap_or(true);
                if !supports_generate {
                    continue;
                }
                let Some(raw_name) = item.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
                let display_name = item
                    .get("displayName")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let context_window = item
                    .get("inputTokenLimit")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize);
                models.push(hyperinfer_core::DiscoveredModel {
                    id: id.to_string(),
                    provider: self.name.clone(),
                    display_name,
                    context_window,
                    pricing: None,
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
        let url = if self.antigravity_mode {
            format!("{}/v1internal:generateContent", self.base_url)
        } else {
            format!(
                "{}/v1beta/models/{}:generateContent",
                self.base_url, request.model
            )
        };

        let body = wrap_request_body(request, self.antigravity_mode);

        let mut req_builder = self
            .http_client
            .post(&url)
            .header("Content-Type", "application/json");

        if self.antigravity_mode || api_key.starts_with("ya29.") {
            req_builder = req_builder.header("Authorization", format!("Bearer {}", api_key));
        } else if !api_key.is_empty() {
            req_builder = req_builder.header("x-goog-api-key", api_key);
        }

        req_builder = apply_extra_headers(req_builder, &self.extra_headers);
        let response = req_builder.json(&body).send().await?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(HyperInferError::ApiError {
                status: status.as_u16(),
                message: error_text,
            });
        }

        let raw_json: serde_json::Value = response.json().await?;
        parse_gemini_response(raw_json, &request.model)
    }

    fn stream(
        &self,
        request: &ChatRequest,
        api_key: &str,
    ) -> Pin<Box<dyn Stream<Item = Result<ChatChunk, HyperInferError>> + Send + 'static>> {
        let url = if self.antigravity_mode {
            format!("{}/v1internal:streamGenerateContent?alt=sse", self.base_url)
        } else {
            format!(
                "{}/v1beta/models/{}:streamGenerateContent?alt=sse",
                self.base_url, request.model
            )
        };

        let body = wrap_request_body(request, self.antigravity_mode);
        let client = self.http_client.clone();
        let api_key = api_key.to_string();
        let model = request.model.clone();
        let antigravity_mode = self.antigravity_mode;
        let extra_headers = self.extra_headers.clone();

        let stream = async_stream::try_stream! {
            let mut req_builder = client
                .post(&url)
                .header("Content-Type", "application/json");

            if antigravity_mode || api_key.starts_with("ya29.") {
                req_builder = req_builder.header("Authorization", format!("Bearer {}", api_key));
            } else if !api_key.is_empty() {
                req_builder = req_builder.header("x-goog-api-key", api_key);
            }

            req_builder = apply_extra_headers(req_builder, &extra_headers);
            let response = req_builder.json(&body).send().await?;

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

            while let Some(bytes) = byte_stream.next().await {
                let bytes = bytes?;
                raw_buf.extend_from_slice(&bytes);

                let mut lines = Vec::new();
                super::drain_lines(&mut raw_buf, &mut lines);

                for line in lines {
                    if line.is_empty() || line.starts_with(':') {
                        continue;
                    }
                    let data = if let Some(d) = line.strip_prefix("data: ") {
                        d.to_owned()
                    } else {
                        continue;
                    };
                    if data == "[DONE]" {
                        return;
                    }

                    match serde_json::from_str::<serde_json::Value>(&data) {
                        Ok(val) => {
                            let chat_resp = parse_gemini_response(val, &model)?;
                            let first = chat_resp.choices.into_iter().next();
                            let (delta, finish_reason, tool_calls) = match first {
                                Some(c) => (c.message.content, c.finish_reason, c.message.tool_calls),
                                None => (String::new(), None, None),
                            };
                            let usage = if chat_resp.usage.input_tokens > 0
                                || chat_resp.usage.output_tokens > 0
                            {
                                Some(chat_resp.usage)
                            } else {
                                None
                            };
                            yield ChatChunk {
                                id: chat_resp.id,
                                model: model.clone(),
                                delta,
                                finish_reason,
                                usage,
                                tool_calls,
                            };
                        }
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
    fn test_gemini_and_antigravity_provider_metadata() {
        let gemini = GeminiProvider::new().unwrap();
        assert_eq!(gemini.name(), "gemini");
        assert_eq!(
            gemini.base_url(),
            "https://generativelanguage.googleapis.com"
        );
        assert!(gemini.supports_streaming());

        let agy = GeminiProvider::new_antigravity().unwrap();
        assert_eq!(agy.name(), "antigravity");
        assert_eq!(agy.base_url(), "https://cloudcode-pa.googleapis.com");
        assert!(agy.supports_streaming());
    }

    #[test]
    fn test_gemini_provider_with_extra_headers() {
        let provider = GeminiProvider::with_base_url_and_headers(
            "https://gateway.example.com/gemini",
            vec![("x-gateway-session".to_string(), "ses_test123".to_string())],
        )
        .unwrap();

        assert_eq!(provider.name(), "gemini");
        assert_eq!(provider.base_url(), "https://gateway.example.com/gemini");
        let headers = provider.extra_headers();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "x-gateway-session");
        assert_eq!(headers[0].1, "ses_test123");
    }

    #[test]
    fn test_gemini_provider_drops_reserved_extra_headers() {
        let provider = GeminiProvider::with_base_url_and_headers(
            "https://example.com",
            vec![
                ("Authorization".to_string(), "Bearer stolen".to_string()),
                ("host".to_string(), "evil.example.com".to_string()),
                ("x-goog-api-key".to_string(), "key123".to_string()),
                ("x-gateway-session".to_string(), "ses_ok".to_string()),
            ],
        )
        .unwrap();
        let headers = provider.extra_headers();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "x-gateway-session");
    }

    #[test]
    fn test_gemini_provider_default_constructors_have_no_extra_headers() {
        let plain =
            GeminiProvider::with_base_url("https://generativelanguage.googleapis.com").unwrap();
        assert!(plain.extra_headers().is_empty());

        let new = GeminiProvider::new().unwrap();
        assert!(new.extra_headers().is_empty());

        let agy = GeminiProvider::new_antigravity().unwrap();
        assert!(agy.extra_headers().is_empty());
    }

    #[test]
    fn test_gemini_and_antigravity_tool_request_translation() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![
                ChatMessage::system("Be concise."),
                ChatMessage::user("Read Cargo.toml"),
                ChatMessage::assistant_with_tools(
                    "",
                    vec![ToolCall {
                        id: "call_1".to_string(),
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"Cargo.toml"}"#.to_string(),
                    }],
                ),
                ChatMessage::tool_result("call_1", "read_file", "[workspace]"),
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

        let gemini_body = wrap_request_body(&req, false);
        assert_eq!(
            gemini_body["systemInstruction"]["parts"][0]["text"],
            "Be concise."
        );
        assert_eq!(
            gemini_body["tools"][0]["functionDeclarations"][0]["name"],
            "read_file"
        );
        assert_eq!(gemini_body["contents"][1]["role"], "model");
        assert_eq!(
            gemini_body["contents"][1]["parts"][0]["functionCall"]["name"],
            "read_file"
        );
        assert_eq!(gemini_body["contents"][2]["role"], "user");
        assert_eq!(
            gemini_body["contents"][2]["parts"][0]["functionResponse"]["name"],
            "read_file"
        );

        let agy_body = wrap_request_body(&req, true);
        assert_eq!(agy_body["model"], "gemini-2.5-pro");
        assert!(agy_body.get("request").is_some());
    }

    #[test]
    fn test_parse_gemini_and_antigravity_tool_response() {
        // Test Antigravity enveloped response with functionCall
        let agy_json = serde_json::json!({
            "response": {
                "responseId": "resp_123",
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [
                            { "text": "I will read the file." },
                            {
                                "functionCall": {
                                    "name": "read_file",
                                    "args": { "path": "src/lib.rs" }
                                }
                            }
                        ]
                    },
                    "finishReason": "STOP"
                }],
                "usageMetadata": {
                    "promptTokenCount": 42,
                    "candidatesTokenCount": 15
                }
            }
        });

        let parsed = parse_gemini_response(agy_json, "gemini-2.5-pro").unwrap();
        assert_eq!(parsed.id, "resp_123");
        assert_eq!(parsed.usage.input_tokens, 42);
        assert_eq!(parsed.usage.output_tokens, 15);
        let msg = &parsed.choices[0].message;
        assert_eq!(msg.content, "I will read the file.");
        let calls = msg.tool_calls.as_ref().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, r#"{"path":"src/lib.rs"}"#);
    }

    #[test]
    fn test_gemini_response_format_json() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            response_format: Some(serde_json::json!({"type": "json_object"})),
            ..Default::default()
        };
        let body = wrap_request_body(&req, false);
        assert_eq!(
            body["generationConfig"]["responseMimeType"],
            "application/json"
        );
    }

    #[test]
    fn test_gemini_multimodal_content_parts() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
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
        let body = wrap_request_body(&req, false);
        let parts = &body["contents"][0]["parts"];
        assert_eq!(parts[0]["text"], "Describe this:");
        assert_eq!(
            parts[1]["file_data"]["file_uri"],
            "https://example.com/img.png"
        );
    }

    #[test]
    fn test_gemini_base64_image() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage {
                role: MessageRole::User,
                content: "".to_string(),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                content_parts: Some(vec![hyperinfer_core::ContentPart::ImageUrl {
                    image_url: hyperinfer_core::ImageUrl {
                        url: "data:image/jpeg;base64,SGVsbG8=".to_string(),
                        detail: None,
                    },
                }]),
            }],
            ..Default::default()
        };
        let body = wrap_request_body(&req, false);
        let parts = &body["contents"][0]["parts"];
        assert_eq!(parts[0]["inline_data"]["mime_type"], "image/jpeg");
        assert_eq!(parts[0]["inline_data"]["data"], "SGVsbG8=");
    }

    #[test]
    fn test_gemini_tool_choice_translation() {
        let req_none = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            tool_choice: Some(serde_json::json!("none")),
            ..Default::default()
        };
        let body_none = wrap_request_body(&req_none, false);
        assert_eq!(
            body_none["toolConfig"]["functionCallingConfig"]["mode"],
            "NONE"
        );

        let req_auto = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            tool_choice: Some(serde_json::json!("auto")),
            ..Default::default()
        };
        let body_auto = wrap_request_body(&req_auto, false);
        assert_eq!(
            body_auto["toolConfig"]["functionCallingConfig"]["mode"],
            "AUTO"
        );

        let req_required = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            tool_choice: Some(serde_json::json!("required")),
            ..Default::default()
        };
        let body_required = wrap_request_body(&req_required, false);
        assert_eq!(
            body_required["toolConfig"]["functionCallingConfig"]["mode"],
            "ANY"
        );

        let req_specific = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            tool_choice: Some(
                serde_json::json!({"type": "function", "function": {"name": "read_file"}}),
            ),
            ..Default::default()
        };
        let body_specific = wrap_request_body(&req_specific, false);
        assert_eq!(
            body_specific["toolConfig"]["functionCallingConfig"]["mode"],
            "ANY"
        );
        assert_eq!(
            body_specific["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
            serde_json::json!(["read_file"])
        );
    }

    #[test]
    fn test_gemini_response_format_json_schema() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": { "answer": { "type": "string" } },
            "required": ["answer"]
        });
        let req = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            response_format: Some(serde_json::json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "answer_schema",
                    "schema": schema
                }
            })),
            ..Default::default()
        };
        let body = wrap_request_body(&req, false);
        assert_eq!(
            body["generationConfig"]["responseMimeType"],
            "application/json"
        );
        assert_eq!(body["generationConfig"]["responseSchema"], schema);
    }

    #[test]
    fn test_gemini_remote_jpeg_mime_type() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage {
                role: MessageRole::User,
                content: "".to_string(),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                content_parts: Some(vec![hyperinfer_core::ContentPart::ImageUrl {
                    image_url: hyperinfer_core::ImageUrl {
                        url: "https://example.com/photo.jpg?size=large".to_string(),
                        detail: None,
                    },
                }]),
            }],
            ..Default::default()
        };
        let body = wrap_request_body(&req, false);
        let parts = &body["contents"][0]["parts"];
        assert_eq!(parts[0]["file_data"]["mime_type"], "image/jpeg");
    }
}
