use super::provider_trait::LlmProvider;
use super::reserved_headers::is_universally_reserved_header;
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use hyperinfer_core::{
    ChatChunk, ChatMessage, ChatRequest, ChatResponse, Choice, EmbeddingData, EmbeddingInput,
    EmbeddingRequest, EmbeddingResponse, EmbeddingUsage, HyperInferError, MessageRole,
    ReasoningEffort, ToolCall, Usage,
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
        // Filter both universal and Gemini-specific reserved headers in one pass
        let filtered: Vec<(String, String)> = extra_headers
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
    if let Some(budget) = request.thinking_budget {
        gen_config.insert(
            "thinkingConfig".to_string(),
            serde_json::json!({ "thinkingBudget": budget }),
        );
    } else if let Some(effort) = request.reasoning_effort {
        let level = match effort {
            ReasoningEffort::Minimal => "MINIMAL",
            ReasoningEffort::Low => "LOW",
            ReasoningEffort::Medium => "MEDIUM",
            ReasoningEffort::High | ReasoningEffort::XHigh | ReasoningEffort::Max => "HIGH",
        };
        gen_config.insert(
            "thinkingConfig".to_string(),
            serde_json::json!({ "thinkingLevel": level }),
        );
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

    async fn embed(
        &self,
        request: &EmbeddingRequest,
        api_key: &str,
    ) -> Result<EmbeddingResponse, HyperInferError> {
        if self.antigravity_mode {
            return Err(HyperInferError::Unsupported(
                "antigravity does not support embeddings".to_string(),
            ));
        }

        let model = request
            .model
            .strip_prefix("models/")
            .unwrap_or(&request.model);

        let input_texts = match &request.input {
            EmbeddingInput::Single(text) => vec![text.clone()],
            EmbeddingInput::Multiple(texts) => texts.clone(),
        };

        let mut all_embeddings = Vec::with_capacity(input_texts.len());
        let mut offset = 0;
        let chunk_size = 100;

        while offset < input_texts.len() {
            let end = std::cmp::min(offset + chunk_size, input_texts.len());
            let chunk = &input_texts[offset..end];

            let is_batch = chunk.len() > 1;
            let body = build_gemini_embed_body(
                model,
                chunk,
                request.dimensions,
                is_batch,
                request.provider_options.as_ref(),
            );

            let url = if is_batch {
                format!(
                    "{}/v1beta/models/{}:batchEmbedContents",
                    self.base_url, model
                )
            } else {
                format!("{}/v1beta/models/{}:embedContent", self.base_url, model)
            };

            let mut req_builder = self
                .http_client
                .post(&url)
                .header("Content-Type", "application/json");

            if api_key.starts_with("ya29.") {
                req_builder = req_builder.header("Authorization", format!("Bearer {}", api_key));
            } else if !api_key.is_empty() {
                req_builder = req_builder.header("x-goog-api-key", api_key);
            }

            let response = req_builder.json(&body).send().await?;

            if !response.status().is_success() {
                let status = response.status();
                let error_text = response.text().await.unwrap_or_default();
                return Err(HyperInferError::ApiError {
                    status: status.as_u16(),
                    message: error_text,
                });
            }

            let raw: serde_json::Value = response.json().await?;
            let chunk_resp = parse_gemini_embed_response(raw, model, chunk.len())?;

            for (i, emb) in chunk_resp.data.into_iter().enumerate() {
                all_embeddings.push(EmbeddingData {
                    index: (offset + i) as u32,
                    embedding: emb.embedding,
                    object: "embedding".to_string(),
                });
            }

            offset = end;
        }

        let total_chars: usize = input_texts.iter().map(|t| t.chars().count()).sum();
        let estimated_tokens = ((total_chars / 4).max(1)) as u32;

        Ok(EmbeddingResponse {
            id: "gemini-embed".to_string(),
            object: "list".to_string(),
            model: request.model.clone(),
            data: all_embeddings,
            usage: EmbeddingUsage {
                prompt_tokens: estimated_tokens,
                total_tokens: estimated_tokens,
            },
        })
    }
}

pub(crate) fn build_gemini_embed_body(
    model: &str,
    texts: &[String],
    dimensions: Option<u32>,
    batch: bool,
    provider_options: Option<&serde_json::Map<String, serde_json::Value>>,
) -> serde_json::Value {
    if batch {
        let requests: Vec<serde_json::Value> = texts
            .iter()
            .map(|text| {
                let mut req = serde_json::Map::new();
                req.insert(
                    "model".to_string(),
                    serde_json::json!(format!("models/{}", model)),
                );
                req.insert(
                    "content".to_string(),
                    serde_json::json!({ "parts": [{ "text": text }] }),
                );
                if let Some(dim) = dimensions {
                    req.insert("outputDimensionality".to_string(), serde_json::json!(dim));
                }
                merge_gemini_options(&mut req, provider_options);
                serde_json::Value::Object(req)
            })
            .collect();
        serde_json::json!({ "requests": requests })
    } else {
        let mut body = serde_json::Map::new();
        body.insert(
            "content".to_string(),
            serde_json::json!({ "parts": [{ "text": &texts[0] }] }),
        );
        if let Some(dim) = dimensions {
            body.insert("outputDimensionality".to_string(), serde_json::json!(dim));
        }
        merge_gemini_options(&mut body, provider_options);
        serde_json::Value::Object(body)
    }
}

/// Merge caller passthrough options without letting them clobber Gemini's
/// own wire keys or any gateway-owned field.
fn merge_gemini_options(
    body: &mut serde_json::Map<String, serde_json::Value>,
    options: Option<&serde_json::Map<String, serde_json::Value>>,
) {
    let Some(options) = options else {
        return;
    };
    for (key, value) in options {
        if matches!(key.as_str(), "model" | "content" | "outputDimensionality") {
            continue;
        }
        if hyperinfer_core::RESERVED_PROVIDER_OPTIONS.contains(&key.as_str()) {
            continue;
        }
        body.insert(key.clone(), value.clone());
    }
}

pub(crate) fn parse_gemini_embed_response(
    body: serde_json::Value,
    model: &str,
    expected_count: usize,
) -> Result<EmbeddingResponse, HyperInferError> {
    let values = if expected_count == 1 {
        let embedding = body["embedding"]["values"]
            .as_array()
            .ok_or_else(|| HyperInferError::ApiError {
                status: 502,
                message: "Gemini embedContent response missing embedding.values".to_string(),
            })?
            .iter()
            .map(|v| {
                v.as_f64().ok_or_else(|| HyperInferError::ApiError {
                    status: 502,
                    message: "Gemini embedding value is not a number".to_string(),
                })
            })
            .collect::<Result<Vec<f64>, _>>()?;
        vec![embedding]
    } else {
        let embeddings =
            body["embeddings"]
                .as_array()
                .ok_or_else(|| HyperInferError::ApiError {
                    status: 502,
                    message: "Gemini batchEmbedContents response missing embeddings array"
                        .to_string(),
                })?;
        if embeddings.len() != expected_count {
            return Err(HyperInferError::ApiError {
                status: 502,
                message: format!(
                    "Gemini returned {} embeddings but expected {}",
                    embeddings.len(),
                    expected_count
                ),
            });
        }
        embeddings
            .iter()
            .map(|emb| {
                emb["values"]
                    .as_array()
                    .ok_or_else(|| HyperInferError::ApiError {
                        status: 502,
                        message: "Gemini embedding missing values".to_string(),
                    })?
                    .iter()
                    .map(|v| {
                        v.as_f64().ok_or_else(|| HyperInferError::ApiError {
                            status: 502,
                            message: "Gemini embedding value is not a number".to_string(),
                        })
                    })
                    .collect::<Result<Vec<f64>, _>>()
            })
            .collect::<Result<Vec<Vec<f64>>, _>>()?
    };

    let data: Vec<EmbeddingData> = values
        .into_iter()
        .enumerate()
        .map(|(i, v)| EmbeddingData {
            index: i as u32,
            embedding: v.into_iter().map(|x| x as f32).collect(),
            object: "embedding".to_string(),
        })
        .collect();

    Ok(EmbeddingResponse {
        id: "gemini-embed".to_string(),
        object: "list".to_string(),
        model: format!("models/{}", model),
        data,
        usage: EmbeddingUsage {
            prompt_tokens: 0,
            total_tokens: 0,
        },
    })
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

    #[test]
    fn test_gemini_embed_body_single() {
        let body = build_gemini_embed_body(
            "text-embedding-004",
            &["hello".to_string()],
            None,
            false,
            None,
        );
        assert_eq!(body["content"]["parts"][0]["text"], "hello");
        assert!(body.get("outputDimensionality").is_none());
    }

    #[test]
    fn test_gemini_embed_body_batch_with_dimensions() {
        let texts = vec!["a".to_string(), "b".to_string()];
        let body = build_gemini_embed_body("text-embedding-004", &texts, Some(256), true, None);
        assert!(body["requests"].is_array());
        assert_eq!(body["requests"].as_array().unwrap().len(), 2);
        assert_eq!(body["requests"][0]["model"], "models/text-embedding-004");
        assert_eq!(body["requests"][0]["outputDimensionality"], 256);
    }

    #[test]
    fn test_gemini_embed_body_forwards_options_without_clobbering() {
        let mut options = serde_json::Map::new();
        options.insert("normalize".to_string(), serde_json::json!(true));
        options.insert("content".to_string(), serde_json::json!("hijack"));
        options.insert("outputDimensionality".to_string(), serde_json::json!(1));

        let body = build_gemini_embed_body(
            "text-embedding-004",
            &["hello".to_string()],
            Some(256),
            false,
            Some(&options),
        );
        assert_eq!(body["normalize"], true);
        assert_eq!(body["outputDimensionality"], 256);
        assert_eq!(body["content"]["parts"][0]["text"], "hello");

        let texts = vec!["a".to_string(), "b".to_string()];
        let body =
            build_gemini_embed_body("text-embedding-004", &texts, None, true, Some(&options));
        assert_eq!(body["requests"][0]["normalize"], true);
        assert_eq!(body["requests"][1]["normalize"], true);
        assert!(body["requests"][0].get("outputDimensionality").is_none());
        assert_eq!(body["requests"][0]["content"]["parts"][0]["text"], "a");
    }

    #[test]
    fn test_gemini_embed_parse_single() {
        let body = serde_json::json!({
            "embedding": { "values": [0.1, 0.2, 0.3] }
        });
        let resp = parse_gemini_embed_response(body, "text-embedding-004", 1).unwrap();
        assert_eq!(resp.data.len(), 1);
        assert_eq!(resp.data[0].embedding.len(), 3);
        assert_eq!(resp.data[0].embedding[0], 0.1f32);
    }

    #[test]
    fn test_gemini_embed_parse_batch() {
        let body = serde_json::json!({
            "embeddings": [
                { "values": [0.1, 0.2] },
                { "values": [0.3, 0.4] }
            ]
        });
        let resp = parse_gemini_embed_response(body, "text-embedding-004", 2).unwrap();
        assert_eq!(resp.data.len(), 2);
        assert_eq!(resp.data[0].index, 0);
        assert_eq!(resp.data[1].index, 1);
    }

    #[test]
    fn test_gemini_embed_models_prefix_normalized() {
        let model = "models/text-embedding-004"
            .strip_prefix("models/")
            .unwrap_or("models/text-embedding-004");
        assert_eq!(model, "text-embedding-004");
        let model2 = "text-embedding-004"
            .strip_prefix("models/")
            .unwrap_or("text-embedding-004");
        assert_eq!(model2, "text-embedding-004");
    }

    #[test]
    fn test_gemini_embed_usage_estimate() {
        let texts = ["hello world".to_string(), "foo bar".to_string()];
        let total_chars: usize = texts.iter().map(|t| t.chars().count()).sum();
        let estimated = ((total_chars / 4).max(1)) as u32;
        assert_eq!(estimated, 4);
    }

    #[tokio::test]
    async fn test_gemini_antigravity_embed_unsupported() {
        let agy = GeminiProvider::new_antigravity().unwrap();
        let request = hyperinfer_core::EmbeddingRequest {
            model: "text-embedding-004".to_string(),
            input: hyperinfer_core::EmbeddingInput::Single("hi".to_string()),
            ..Default::default()
        };
        let err = agy.embed(&request, "key").await.unwrap_err();
        assert!(matches!(
            err,
            hyperinfer_core::HyperInferError::Unsupported(_)
        ));
    }

    #[test]
    fn test_gemini_embed_chunks_150_into_100_plus_50() {
        let input_texts: Vec<String> = (0..150).map(|i| format!("text {}", i)).collect();
        let chunk_size = 100;
        let mut chunks = Vec::new();
        let mut offset = 0;
        while offset < input_texts.len() {
            let end = std::cmp::min(offset + chunk_size, input_texts.len());
            chunks.push(&input_texts[offset..end]);
            offset = end;
        }
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), 100);
        assert_eq!(chunks[1].len(), 50);
    }

    #[test]
    fn test_gemini_reasoning_effort_maps_to_thinking_level() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            reasoning_effort: Some(ReasoningEffort::High),
            thinking_budget: None,
            ..Default::default()
        };

        let body = build_gemini_request_body(&req);

        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
        assert_eq!(
            body["generationConfig"]["thinkingConfig"].get("thinkingBudget"),
            None
        );
    }

    #[test]
    fn test_gemini_thinking_budget_maps_to_thinking_budget() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            reasoning_effort: None,
            thinking_budget: Some(1024),
            ..Default::default()
        };

        let body = build_gemini_request_body(&req);

        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            1024
        );
        assert_eq!(
            body["generationConfig"]["thinkingConfig"].get("thinkingLevel"),
            None
        );

        let req_none = ChatRequest {
            model: "gemini-2.5-pro".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            temperature: Some(0.7),
            reasoning_effort: None,
            thinking_budget: None,
            ..Default::default()
        };
        let body_none = build_gemini_request_body(&req_none);
        assert_eq!(body_none["generationConfig"].get("thinkingConfig"), None);
    }
}
