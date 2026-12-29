use super::provider_trait::LlmProvider;
use super::reserved_headers::is_universally_reserved_header;
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use hyperinfer_core::{
    ChatChunk, ChatMessage, ChatRequest, ChatResponse, Choice, EmbeddingData, EmbeddingInput,
    EmbeddingRequest, EmbeddingResponse, EmbeddingUsage, HyperInferError, MessageRole, ToolCall,
    Usage,
};
use reqwest::Client;
use std::pin::Pin;

pub struct OpenAiProvider {
    http_client: Client,
    name: String,
    base_url: String,
    extra_headers: Vec<(String, String)>,
}

impl OpenAiProvider {
    pub fn new() -> Result<Self, reqwest::Error> {
        Self::with_name_and_base_url("openai", "https://api.openai.com")
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self, reqwest::Error> {
        Self::with_name_and_base_url("openai", base_url)
    }

    pub fn with_name_and_base_url(
        name: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Result<Self, reqwest::Error> {
        Self::with_name_base_url_and_headers(name, base_url, Vec::new())
    }

    /// Like [`with_name_and_base_url`], but every outgoing request also
    /// carries `extra_headers` (e.g. gateway-mandated session headers).
    /// Reserved names (auth/framing/hop-by-hop) are dropped: reqwest's
    /// `RequestBuilder::header()` appends, so an extra `Authorization`
    /// would otherwise ride alongside the real credential.
    pub fn with_name_base_url_and_headers(
        name: impl Into<String>,
        base_url: impl Into<String>,
        extra_headers: Vec<(String, String)>,
    ) -> Result<Self, reqwest::Error> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        // Filter both universal and OpenAI-specific reserved headers in one pass
        let extra_headers = extra_headers
            .into_iter()
            .filter(|(name, _)| !is_reserved_extra_header(name))
            .collect();
        Ok(Self {
            http_client: Client::builder()
                .timeout(std::time::Duration::from_secs(300))
                .build()?,
            name: name.into(),
            base_url,
            extra_headers,
        })
    }

    /// The extra headers attached to every request (empty by default).
    pub fn extra_headers(&self) -> &[(String, String)] {
        &self.extra_headers
    }

    fn is_official_openai(&self) -> bool {
        self.base_url.eq_ignore_ascii_case("https://api.openai.com")
    }

    fn v1_endpoint(&self, path: &str) -> String {
        let base = self.base_url.trim_end_matches('/');
        if base.ends_with("/v1") {
            format!("{base}/{path}")
        } else {
            format!("{base}/v1/{path}")
        }
    }
}

fn is_reserved_extra_header(name: &str) -> bool {
    // Universal reserved headers (shared across all providers)
    if is_universally_reserved_header(name) {
        return true;
    }
    // OpenAI-specific: we set these ourselves
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "content-encoding" | "keep-alive" | "proxy-authenticate" | "te" | "trailer" | "upgrade"
    )
}

/// Attach `extra_headers` to a request builder. Reserved names were already
/// dropped at construction; ordering does not protect the standard headers
/// because reqwest's `RequestBuilder::header()` appends rather than
/// replaces.
fn apply_extra_headers(
    req_builder: reqwest::RequestBuilder,
    extra_headers: &[(String, String)],
) -> reqwest::RequestBuilder {
    let mut req_builder = req_builder;
    for (name, value) in extra_headers {
        req_builder = req_builder.header(name, value);
    }
    req_builder
}

// Clone is required by LlmProvider supertrait. The HTTP client is cheap to clone.
impl Clone for OpenAiProvider {
    fn clone(&self) -> Self {
        Self {
            http_client: self.http_client.clone(),
            name: self.name.clone(),
            base_url: self.base_url.clone(),
            extra_headers: self.extra_headers.clone(),
        }
    }
}

#[cfg(test)]
pub(crate) fn chat_request_to_openai_body(request: &ChatRequest) -> serde_json::Value {
    chat_request_to_openai_body_with_compat(request, false)
}

pub(crate) fn chat_request_to_openai_body_with_compat(
    request: &ChatRequest,
    allow_compat_extensions: bool,
) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    body.insert("model".to_string(), serde_json::json!(request.model));

    let messages: Vec<serde_json::Value> = request
        .messages
        .iter()
        .map(|m| {
            let mut msg = serde_json::Map::new();
            msg.insert("role".to_string(), serde_json::json!(m.role));
            if let Some(parts) = m.content_parts.as_ref().filter(|p| !p.is_empty()) {
                let oai_parts: Vec<serde_json::Value> = parts
                    .iter()
                    .map(|p| match p {
                        hyperinfer_core::ContentPart::Text { text } => {
                            serde_json::json!({ "type": "text", "text": text })
                        }
                        hyperinfer_core::ContentPart::ImageUrl { image_url } => {
                            let mut img = serde_json::Map::new();
                            img.insert("type".to_string(), serde_json::json!("image_url"));
                            let mut url_obj = serde_json::Map::new();
                            url_obj.insert("url".to_string(), serde_json::json!(image_url.url));
                            if let Some(ref detail) = image_url.detail {
                                url_obj.insert("detail".to_string(), serde_json::json!(detail));
                            }
                            img.insert("image_url".to_string(), serde_json::Value::Object(url_obj));
                            serde_json::Value::Object(img)
                        }
                    })
                    .collect();
                msg.insert("content".to_string(), serde_json::json!(oai_parts));
            } else if m.tool_calls.is_some() && m.content.is_empty() {
                msg.insert("content".to_string(), serde_json::Value::Null);
            } else {
                msg.insert("content".to_string(), serde_json::json!(m.content));
            }
            if let Some(ref calls) = m.tool_calls {
                let oai_calls: Vec<serde_json::Value> = calls
                    .iter()
                    .map(|tc| {
                        serde_json::json!({
                            "id": tc.id,
                            "type": "function",
                            "function": {
                                "name": tc.name,
                                "arguments": tc.arguments,
                            }
                        })
                    })
                    .collect();
                msg.insert("tool_calls".to_string(), serde_json::json!(oai_calls));
            }
            if let Some(ref tool_call_id) = m.tool_call_id {
                msg.insert("tool_call_id".to_string(), serde_json::json!(tool_call_id));
            }
            if let Some(ref name) = m.name {
                msg.insert("name".to_string(), serde_json::json!(name));
            }
            serde_json::Value::Object(msg)
        })
        .collect();

    body.insert("messages".to_string(), serde_json::json!(messages));
    if let Some(temperature) = request.temperature {
        body.insert("temperature".to_string(), serde_json::json!(temperature));
    }
    if let Some(max_tokens) = request.max_tokens {
        body.insert("max_tokens".to_string(), serde_json::json!(max_tokens));
    }
    if let Some(stop) = &request.stop {
        body.insert("stop".to_string(), serde_json::json!(stop));
    }
    if let Some(tools) = &request.tools {
        if !tools.is_empty() {
            let oai_tools: Vec<serde_json::Value> = tools
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        }
                    })
                })
                .collect();
            body.insert("tools".to_string(), serde_json::json!(oai_tools));
        }
    }
    if let Some(ref tool_choice) = request.tool_choice {
        body.insert("tool_choice".to_string(), tool_choice.clone());
    }
    if let Some(ref response_format) = request.response_format {
        body.insert("response_format".to_string(), response_format.clone());
    }
    if let Some(effort) = request.reasoning_effort {
        let effort_str =
            if !allow_compat_extensions && effort == hyperinfer_core::ReasoningEffort::Max {
                "xhigh"
            } else {
                effort.as_str()
            };
        body.insert(
            "reasoning_effort".to_string(),
            serde_json::json!(effort_str),
        );
    }
    if allow_compat_extensions {
        if let Some(budget) = request.thinking_budget {
            body.insert("thinking_budget".to_string(), serde_json::json!(budget));
        }
    }
    serde_json::Value::Object(body)
}

pub(crate) fn embedding_request_to_openai_body(request: &EmbeddingRequest) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    body.insert("model".to_string(), serde_json::json!(request.model));
    body.insert("input".to_string(), serde_json::json!(request.input));
    if let Some(dimensions) = request.dimensions {
        body.insert("dimensions".to_string(), serde_json::json!(dimensions));
    }
    if let Some(user) = &request.user {
        body.insert("user".to_string(), serde_json::json!(user));
    }
    if let Some(options) = &request.provider_options {
        for (key, value) in options {
            if hyperinfer_core::RESERVED_PROVIDER_OPTIONS.contains(&key.as_str()) {
                continue;
            }
            body.insert(key.clone(), value.clone());
        }
    }
    serde_json::Value::Object(body)
}

pub(crate) fn parse_openai_embedding_response(
    body: serde_json::Value,
    expected_count: usize,
) -> Result<EmbeddingResponse, HyperInferError> {
    #[derive(serde::Deserialize)]
    struct OpenAiEmbeddingResponse {
        #[serde(default)]
        id: String,
        data: Vec<OpenAiEmbeddingData>,
        #[serde(default)]
        usage: OpenAiEmbeddingUsage,
    }

    #[derive(serde::Deserialize)]
    struct OpenAiEmbeddingData {
        index: u32,
        embedding: serde_json::Value,
    }

    #[derive(serde::Deserialize, Default)]
    struct OpenAiEmbeddingUsage {
        #[serde(default)]
        prompt_tokens: u32,
        #[serde(default)]
        total_tokens: u32,
    }

    let data: OpenAiEmbeddingResponse =
        serde_json::from_value(body).map_err(|e| HyperInferError::ApiError {
            status: 502,
            message: format!("failed to parse OpenAI embedding response: {}", e),
        })?;

    if data.data.len() != expected_count {
        return Err(HyperInferError::ApiError {
            status: 502,
            message: format!(
                "OpenAI returned {} embeddings but expected {}",
                data.data.len(),
                expected_count
            ),
        });
    }

    let mut seen_indices = std::collections::HashSet::new();
    for item in &data.data {
        if item.index >= expected_count as u32 {
            return Err(HyperInferError::ApiError {
                status: 502,
                message: format!(
                    "OpenAI returned embedding with index {} but expected < {}",
                    item.index, expected_count
                ),
            });
        }
        if !seen_indices.insert(item.index) {
            return Err(HyperInferError::ApiError {
                status: 502,
                message: format!("OpenAI returned duplicate embedding index {}", item.index),
            });
        }
    }

    let mut embeddings = Vec::with_capacity(expected_count);
    for item in data.data {
        let values = match &item.embedding {
            serde_json::Value::Array(arr) => arr
                .iter()
                .map(|v| match v {
                    serde_json::Value::Number(n) => {
                        n.as_f64().ok_or_else(|| HyperInferError::ApiError {
                            status: 502,
                            message: "embedding value is not a number".to_string(),
                        })
                    }
                    _ => Err(HyperInferError::ApiError {
                        status: 502,
                        message: "embedding value is not a number".to_string(),
                    }),
                })
                .collect::<Result<Vec<f64>, _>>()?,
            _ => {
                return Err(HyperInferError::ApiError {
                    status: 502,
                    message: "embedding is not an array of floats".to_string(),
                });
            }
        };
        embeddings.push(EmbeddingData {
            index: item.index,
            embedding: values.into_iter().map(|v| v as f32).collect(),
            object: "embedding".to_string(),
        });
    }
    embeddings.sort_by_key(|e| e.index);

    Ok(EmbeddingResponse {
        id: data.id,
        object: "list".to_string(),
        model: String::new(),
        data: embeddings,
        usage: EmbeddingUsage {
            prompt_tokens: data.usage.prompt_tokens,
            total_tokens: data.usage.total_tokens,
        },
    })
}

#[async_trait]
impl LlmProvider for OpenAiProvider {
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
        let url = self.v1_endpoint("models");
        let req = self.http_client.get(&url);
        let req = apply_extra_headers(req, &self.extra_headers);
        let resp = req.bearer_auth(api_key).send().await?;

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
                let display_name = item.get("name").and_then(|v| v.as_str()).map(String::from);
                let context_window = item
                    .get("context_length")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize);
                let pricing = item.get("pricing").and_then(|p| {
                    let parse_tok = |k: &str| {
                        p.get(k)
                            .and_then(|v| {
                                v.as_f64()
                                    .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
                            })
                            .filter(|&v| v >= 0.0)
                            .map(|v| v * 1_000_000.0)
                    };
                    let input = parse_tok("prompt")?;
                    let output = parse_tok("completion").unwrap_or(0.0);
                    Some(hyperinfer_core::ModelPricing {
                        input_per_1m_usd: input,
                        output_per_1m_usd: output,
                        cache_read_per_1m_usd: parse_tok("input_cache_read"),
                        cache_write_per_1m_usd: parse_tok("input_cache_write"),
                        reasoning_per_1m_usd: parse_tok("internal_reasoning"),
                    })
                });

                models.push(hyperinfer_core::DiscoveredModel {
                    id: id.to_string(),
                    provider: self.name.clone(),
                    display_name,
                    context_window,
                    pricing,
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
        let url = format!("{}/v1/chat/completions", self.base_url);
        let body = chat_request_to_openai_body_with_compat(request, !self.is_official_openai());

        let mut req_builder = self
            .http_client
            .post(&url)
            .header("Content-Type", "application/json");
        // Extras first so they can never clobber the standard headers.
        req_builder = apply_extra_headers(req_builder, &self.extra_headers);
        if !api_key.is_empty() {
            req_builder = req_builder.header("Authorization", format!("Bearer {}", api_key));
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

        #[derive(serde::Deserialize)]
        struct OpenAiResponse {
            #[serde(default)]
            id: String,
            choices: Vec<OpenAiChoice>,
            #[serde(default)]
            usage: UsageDetail,
        }

        #[derive(serde::Deserialize)]
        struct OpenAiChoice {
            index: u32,
            message: Message,
            finish_reason: Option<String>,
        }

        #[derive(serde::Deserialize)]
        struct Message {
            role: String,
            #[serde(default)]
            content: Option<String>,
            #[serde(default)]
            tool_calls: Option<Vec<OpenAiToolCall>>,
        }

        #[derive(serde::Deserialize)]
        struct OpenAiToolCall {
            id: String,
            function: OpenAiFunctionCall,
        }

        #[derive(serde::Deserialize)]
        struct OpenAiFunctionCall {
            name: String,
            arguments: String,
        }

        #[derive(serde::Deserialize, Default)]
        #[allow(dead_code)]
        struct UsageDetail {
            #[serde(default)]
            prompt_tokens: u32,
            #[serde(default)]
            completion_tokens: u32,
            #[serde(default)]
            total_tokens: u32,
        }

        let data: OpenAiResponse = response.json().await?;

        Ok(ChatResponse {
            id: data.id,
            model: request.model.clone(),
            choices: data
                .choices
                .into_iter()
                .map(|c| {
                    let tool_calls = c.message.tool_calls.map(|calls| {
                        calls
                            .into_iter()
                            .map(|tc| ToolCall {
                                id: tc.id,
                                name: tc.function.name,
                                arguments: tc.function.arguments,
                            })
                            .collect()
                    });
                    Choice {
                        index: c.index,
                        message: ChatMessage {
                            role: match c.message.role.as_str() {
                                "assistant" => MessageRole::Assistant,
                                "user" => MessageRole::User,
                                "system" => MessageRole::System,
                                "tool" => MessageRole::Tool,
                                other => {
                                    tracing::warn!(
                                        "Unknown OpenAI role '{}', defaulting to Assistant",
                                        other
                                    );
                                    MessageRole::Assistant
                                }
                            },
                            content: c.message.content.unwrap_or_default(),
                            tool_calls,
                            tool_call_id: None,
                            name: None,
                            content_parts: None,
                        },
                        finish_reason: c.finish_reason,
                    }
                })
                .collect(),
            usage: Usage {
                input_tokens: data.usage.prompt_tokens,
                output_tokens: data.usage.completion_tokens,
                ..Default::default()
            },
        })
    }

    fn stream(
        &self,
        request: &ChatRequest,
        api_key: &str,
    ) -> Pin<Box<dyn Stream<Item = Result<ChatChunk, HyperInferError>> + Send + 'static>> {
        let url = format!("{}/v1/chat/completions", self.base_url);
        let mut body_val =
            chat_request_to_openai_body_with_compat(request, !self.is_official_openai());
        if let Some(body) = body_val.as_object_mut() {
            body.insert("stream".to_string(), serde_json::json!(true));
            body.insert(
                "stream_options".to_string(),
                serde_json::json!({ "include_usage": true }),
            );
        }
        let body = body_val;
        let client = self.http_client.clone();
        let api_key = api_key.to_string();
        let extra_headers = self.extra_headers.clone();

        let stream = async_stream::try_stream! {
            let mut req_builder = client
                .post(&url)
                .header("Content-Type", "application/json");
            // Extras first so they can never clobber the standard headers.
            for (name, value) in &extra_headers {
                req_builder = req_builder.header(name, value);
            }
            if !api_key.is_empty() {
                req_builder = req_builder.header("Authorization", format!("Bearer {}", api_key));
            }
            let response = req_builder
                .json(&body)
                .send()
                .await?;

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
            let mut pending_tool_calls: std::collections::BTreeMap<usize, hyperinfer_core::ToolCall> =
                std::collections::BTreeMap::new();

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
                    if data == "[DONE]" {
                        return;
                    }

                    #[derive(serde::Deserialize)]
                    struct StreamChoice {
                        delta: DeltaContent,
                        finish_reason: Option<String>,
                    }
                    #[derive(serde::Deserialize)]
                    struct DeltaToolCallFunction {
                        #[serde(default)]
                        name: Option<String>,
                        #[serde(default)]
                        arguments: Option<String>,
                    }
                    #[derive(serde::Deserialize)]
                    struct DeltaToolCall {
                        #[serde(default)]
                        index: Option<usize>,
                        #[serde(default)]
                        id: Option<String>,
                        #[serde(default)]
                        function: Option<DeltaToolCallFunction>,
                    }
                    #[derive(serde::Deserialize)]
                    struct DeltaContent {
                        #[serde(default)]
                        content: Option<String>,
                        #[serde(default)]
                        tool_calls: Option<Vec<DeltaToolCall>>,
                    }
                    #[derive(serde::Deserialize)]
                    struct StreamEvent {
                        #[serde(default)]
                        id: String,
                        #[serde(default)]
                        model: String,
                        #[serde(default)]
                        choices: Vec<StreamChoice>,
                        usage: Option<OpenAiStreamUsage>,
                    }
                    #[derive(serde::Deserialize)]
                    struct OpenAiStreamUsage {
                        prompt_tokens: u32,
                        completion_tokens: u32,
                    }
                    #[derive(serde::Deserialize)]
                    struct OpenAiStreamError {
                        error: OpenAiErrorDetail,
                    }
                    #[derive(serde::Deserialize)]
                    struct OpenAiErrorDetail {
                        message: String,
                    }

                    if let Ok(err_event) = serde_json::from_str::<OpenAiStreamError>(&data) {
                        Err(HyperInferError::StreamParse {
                            message: err_event.error.message,
                            raw: data.clone(),
                        })?;
                        return;
                    }

                    match serde_json::from_str::<StreamEvent>(&data) {
                        Ok(event) => {
                            let finish_reason = event.choices.first()
                                .and_then(|c| c.finish_reason.clone());
                            let delta = event.choices.first()
                                .and_then(|c| c.delta.content.clone())
                                .unwrap_or_default();
                            if let Some(calls) = event
                                .choices
                                .first()
                                .and_then(|c| c.delta.tool_calls.as_ref())
                            {
                                for (pos, tc) in calls.iter().enumerate() {
                                    let idx = tc.index.unwrap_or(pos);
                                    let entry = pending_tool_calls.entry(idx).or_insert_with(|| {
                                        hyperinfer_core::ToolCall {
                                            id: String::new(),
                                            name: String::new(),
                                            arguments: String::new(),
                                        }
                                    });
                                    if let Some(ref id) = tc.id {
                                        if !id.is_empty() {
                                            entry.id = id.clone();
                                        }
                                    }
                                    if let Some(ref func) = tc.function {
                                        if let Some(ref name) = func.name {
                                            if !name.is_empty() {
                                                entry.name = name.clone();
                                            }
                                        }
                                        if let Some(ref args) = func.arguments {
                                            entry.arguments.push_str(args);
                                        }
                                    }
                                }
                            }
                            let tool_calls = if finish_reason.is_some()
                                && !pending_tool_calls.is_empty()
                            {
                                Some(
                                    std::mem::take(&mut pending_tool_calls)
                                        .into_values()
                                        .collect::<Vec<_>>(),
                                )
                            } else {
                                None
                            };
                            let usage = event.usage.map(|u| Usage {
                                input_tokens: u.prompt_tokens,
                                output_tokens: u.completion_tokens,
                                ..Default::default()
                            });

                            yield ChatChunk {
                                id: event.id,
                                model: event.model,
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
        let url = self.v1_endpoint("embeddings");
        let body = embedding_request_to_openai_body(request);

        let mut req_builder = self
            .http_client
            .post(&url)
            .header("Content-Type", "application/json");
        req_builder = apply_extra_headers(req_builder, &self.extra_headers);
        if !api_key.is_empty() {
            req_builder = req_builder.header("Authorization", format!("Bearer {}", api_key));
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

        let input_count = match &request.input {
            EmbeddingInput::Single(_) => 1,
            EmbeddingInput::Multiple(texts) => texts.len(),
        };

        let mut resp = parse_openai_embedding_response(raw, input_count)?;
        resp.model = request.model.clone();
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperinfer_core::ToolDefinition;

    #[test]
    fn test_openai_provider_name() {
        let provider = OpenAiProvider::new().unwrap();
        assert_eq!(provider.name(), "openai");
    }

    #[test]
    fn test_openai_provider_with_extra_headers() {
        let provider = OpenAiProvider::with_name_base_url_and_headers(
            "opencode-go",
            "https://opencode.ai/inference/go/openai/",
            vec![("x-opencode-session".to_string(), "ses_test123".to_string())],
        )
        .unwrap();

        assert_eq!(provider.name(), "opencode-go");
        assert_eq!(
            provider.base_url(),
            "https://opencode.ai/inference/go/openai"
        );
        let headers = provider.extra_headers();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "x-opencode-session");
        assert_eq!(headers[0].1, "ses_test123");
    }

    #[test]
    fn test_openai_provider_drops_reserved_extra_headers() {
        let provider = OpenAiProvider::with_name_base_url_and_headers(
            "x",
            "https://example.com",
            vec![
                ("Authorization".to_string(), "Bearer stolen".to_string()),
                ("host".to_string(), "evil.example.com".to_string()),
                ("x-opencode-session".to_string(), "ses_ok".to_string()),
            ],
        )
        .unwrap();
        let headers = provider.extra_headers();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "x-opencode-session");
    }

    #[test]
    fn test_openai_provider_default_constructors_have_no_extra_headers() {
        let plain = OpenAiProvider::with_name_and_base_url("ollama", "http://x:11434").unwrap();
        assert!(plain.extra_headers().is_empty());

        let new = OpenAiProvider::new().unwrap();
        assert!(new.extra_headers().is_empty());
    }

    #[test]
    fn test_openai_provider_base_url() {
        let provider = OpenAiProvider::new().unwrap();
        assert_eq!(provider.base_url(), "https://api.openai.com");

        let custom =
            OpenAiProvider::with_name_and_base_url("ollama", "http://localhost:11434/").unwrap();
        assert_eq!(custom.name(), "ollama");
        assert_eq!(custom.base_url(), "http://localhost:11434");
    }

    #[test]
    fn test_openai_provider_supports_streaming() {
        let provider = OpenAiProvider::new().unwrap();
        assert!(provider.supports_streaming());
    }

    #[test]
    fn test_openai_tool_request_translation() {
        let req = ChatRequest {
            model: "gpt-4o".to_string(),
            messages: vec![
                ChatMessage::user("Read Cargo.toml"),
                ChatMessage::assistant_with_tools(
                    "",
                    vec![ToolCall {
                        id: "call_abc".to_string(),
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"Cargo.toml"}"#.to_string(),
                    }],
                ),
                ChatMessage::tool_result("call_abc", "read_file", "[workspace]"),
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

        let body = chat_request_to_openai_body(&req);
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "read_file");
        assert_eq!(body["messages"][1]["tool_calls"][0]["id"], "call_abc");
        assert_eq!(body["messages"][2]["role"], "tool");
        assert_eq!(body["messages"][2]["tool_call_id"], "call_abc");
    }

    #[test]
    fn test_openai_tool_choice_and_response_format() {
        let req = ChatRequest {
            model: "gpt-4o".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            tool_choice: Some(serde_json::json!("auto")),
            response_format: Some(serde_json::json!({"type": "json_object"})),
            ..Default::default()
        };
        let body = chat_request_to_openai_body(&req);
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["response_format"]["type"], "json_object");
    }

    #[test]
    fn test_openai_multimodal_content_parts() {
        let req = ChatRequest {
            model: "gpt-4o".to_string(),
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
                            detail: Some("high".to_string()),
                        },
                    },
                ]),
            }],
            ..Default::default()
        };
        let body = chat_request_to_openai_body(&req);
        let content = &body["messages"][0]["content"];
        assert!(content.is_array());
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "Describe this:");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(
            content[1]["image_url"]["url"],
            "https://example.com/img.png"
        );
        assert_eq!(content[1]["image_url"]["detail"], "high");
    }

    #[test]
    fn test_openai_strict_omits_thinking_budget_and_maps_max_to_xhigh() {
        let req = ChatRequest {
            model: "gpt-5".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            reasoning_effort: Some(hyperinfer_core::ReasoningEffort::Max),
            thinking_budget: Some(1024),
            ..Default::default()
        };
        let body = chat_request_to_openai_body_with_compat(&req, false);
        assert_eq!(body["reasoning_effort"], "xhigh");
        assert!(body.get("thinking_budget").is_none());
    }

    #[test]
    fn test_openai_compat_includes_reasoning_effort_and_thinking_budget() {
        let req = ChatRequest {
            model: "gpt-5".to_string(),
            messages: vec![ChatMessage::user("Hello")],
            reasoning_effort: Some(hyperinfer_core::ReasoningEffort::Max),
            thinking_budget: Some(1024),
            ..Default::default()
        };
        let body = chat_request_to_openai_body_with_compat(&req, true);
        assert_eq!(body["reasoning_effort"], "max");
        assert_eq!(body["thinking_budget"], 1024);
    }

    #[test]
    fn test_openai_v1_endpoint_normalizes() {
        let p1 = OpenAiProvider::with_name_base_url_and_headers(
            "openai",
            "https://api.openai.com",
            vec![],
        )
        .unwrap();
        assert_eq!(
            p1.v1_endpoint("embeddings"),
            "https://api.openai.com/v1/embeddings"
        );

        let p2 = OpenAiProvider::with_name_base_url_and_headers("openai", "http://x/v1", vec![])
            .unwrap();
        assert_eq!(p2.v1_endpoint("embeddings"), "http://x/v1/embeddings");

        let p3 = OpenAiProvider::with_name_base_url_and_headers("openai", "http://x/v1/", vec![])
            .unwrap();
        assert_eq!(p3.v1_endpoint("embeddings"), "http://x/v1/embeddings");
    }

    #[test]
    fn test_openai_embedding_body_string_and_array() {
        let req = EmbeddingRequest {
            model: "text-embedding-3-small".to_string(),
            input: EmbeddingInput::Single("hello".to_string()),
            dimensions: None,
            encoding_format: None,
            user: None,
            ..Default::default()
        };
        let body = embedding_request_to_openai_body(&req);
        assert_eq!(body["model"], "text-embedding-3-small");
        assert_eq!(body["input"], "hello");

        let req2 = EmbeddingRequest {
            model: "text-embedding-3-small".to_string(),
            input: EmbeddingInput::Multiple(vec!["a".to_string(), "b".to_string()]),
            dimensions: None,
            encoding_format: None,
            user: None,
            ..Default::default()
        };
        let body2 = embedding_request_to_openai_body(&req2);
        assert!(body2["input"].is_array());
        assert_eq!(body2["input"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn test_openai_embedding_body_forwards_provider_options() {
        let mut options = serde_json::Map::new();
        options.insert("output_dtype".to_string(), serde_json::json!("int8"));
        options.insert("dimensions".to_string(), serde_json::json!(999));
        options.insert("truncation".to_string(), serde_json::json!({"mode": "end"}));
        let req = EmbeddingRequest {
            model: "text-embedding-3-small".to_string(),
            input: EmbeddingInput::Single("hello".to_string()),
            dimensions: Some(256),
            provider_options: Some(options),
            ..Default::default()
        };
        let body = embedding_request_to_openai_body(&req);
        assert_eq!(body["output_dtype"], "int8");
        // The typed field wins over a passthrough attempt.
        assert_eq!(body["dimensions"], 256);
        assert!(body.get("truncation").is_none());
    }

    #[test]
    fn test_openai_embedding_body_dimensions_and_user_no_encoding_format() {
        let req = EmbeddingRequest {
            model: "text-embedding-3-small".to_string(),
            input: EmbeddingInput::Single("hello".to_string()),
            dimensions: Some(256),
            encoding_format: None,
            user: Some("user-123".to_string()),
            ..Default::default()
        };
        let body = embedding_request_to_openai_body(&req);
        assert_eq!(body["dimensions"], 256);
        assert_eq!(body["user"], "user-123");
        assert!(body.get("encoding_format").is_none());
    }

    #[test]
    fn test_openai_embedding_parse_sorts_and_reads_usage() {
        let body = serde_json::json!({
            "id": "emb-1",
            "data": [
                {"index": 1, "embedding": [0.2, 0.3]},
                {"index": 0, "embedding": [0.1, 0.2]}
            ],
            "usage": {"prompt_tokens": 10, "total_tokens": 10}
        });
        let resp = parse_openai_embedding_response(body, 2).unwrap();
        assert_eq!(resp.id, "emb-1");
        assert_eq!(resp.data.len(), 2);
        assert_eq!(resp.data[0].index, 0);
        assert_eq!(resp.data[1].index, 1);
        assert_eq!(resp.usage.prompt_tokens, 10);
        assert_eq!(resp.usage.total_tokens, 10);
    }

    #[test]
    fn test_openai_embedding_parse_rejects_duplicate_index() {
        let body = serde_json::json!({
            "id": "emb-1",
            "data": [
                {"index": 0, "embedding": [0.1]},
                {"index": 0, "embedding": [0.2]}
            ]
        });
        let err = parse_openai_embedding_response(body, 2).unwrap_err();
        assert!(err.to_string().contains("duplicate"));
    }

    #[test]
    fn test_openai_embedding_parse_rejects_out_of_range_index() {
        let body = serde_json::json!({
            "id": "emb-1",
            "data": [
                {"index": 0, "embedding": [0.1]},
                {"index": 5, "embedding": [0.2]}
            ]
        });
        let err = parse_openai_embedding_response(body, 2).unwrap_err();
        assert!(err.to_string().contains("index"));
    }

    #[test]
    fn test_openai_embedding_parse_rejects_count_mismatch() {
        let body = serde_json::json!({
            "id": "emb-1",
            "data": [
                {"index": 0, "embedding": [0.1]}
            ]
        });
        let err = parse_openai_embedding_response(body, 2).unwrap_err();
        assert!(err.to_string().contains("returned 1"));
    }

    #[test]
    fn test_openai_embedding_parse_rejects_base64_string() {
        let body = serde_json::json!({
            "id": "emb-1",
            "data": [
                {"index": 0, "embedding": "base64string"}
            ]
        });
        let err = parse_openai_embedding_response(body, 1).unwrap_err();
        assert!(err.to_string().contains("not an array"));
    }

    #[test]
    fn test_openai_embedding_parse_missing_data_is_error() {
        let body = serde_json::json!({
            "id": "emb-1"
        });
        let err = parse_openai_embedding_response(body, 1).unwrap_err();
        assert!(err.to_string().contains("data"));
    }
}
