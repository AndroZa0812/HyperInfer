# Embeddings Guide

HyperInfer exposes an OpenAI-compatible embeddings endpoint at `POST /v1/embeddings`. It accepts text input (single string or array), routes it to the configured embedding model, and returns dense vectors along with usage information.

## 1. The Endpoint

```bash
POST /v1/embeddings
Content-Type: application/json
Authorization: Bearer <virtual-key>
```

The request and response shapes match the [OpenAI Embeddings API](https://platform.openai.com/docs/api-reference/embeddings), so existing OpenAI SDKs and client libraries work without modification.

## 2. Authentication & Quotas

Embeddings use the same virtual-key authentication and quota system as chat completions:

- **Authentication**: Pass a virtual API key via `Authorization: Bearer <key>`.
- **Rate limits**: Per-team and per-key RPM/TPM quotas apply. Token counts are estimated from input length (characters ÷ 4) when the provider does not report usage.
- **Budget & usage**: Requests are logged and billed through the same cost accounting pipeline as chat.

## 3. Request Fields

| Field | Type | Required | Description |
| :--- | :--- | :--- | :--- |
| `model` | `string` | Yes | The embedding model name (e.g., `text-embedding-3-small`). |
| `input` | `string` or `string[]` | Yes | The text(s) to embed. Pass a single string or an array of strings. |
| `dimensions` | `integer` | No | Output vector dimensionality. Supported by OpenAI `text-embedding-3-*` and Gemini models. |
| `encoding_format` | `string` | No | `"float"` (default) or `"base64"`. Base64 encodes the response vectors; upstreams are always queried for floats. |
| `user` | `string` | No | Optional identifier for deduplication or analytics. |

## 4. Examples

### 4.1. Single String Input

```bash
curl -X POST http://localhost:8080/v1/embeddings \
  -H "Authorization: Bearer sk-virtual-abc123" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "text-embedding-3-small",
    "input": "The quick brown fox jumps over the lazy dog"
  }'
```

Response:

```json
{
  "object": "list",
  "data": [
    {
      "object": "embedding",
      "index": 0,
      "embedding": [0.012, -0.034, 0.056, ...]
    }
  ],
  "model": "text-embedding-3-small",
  "usage": {
    "prompt_tokens": 9,
    "total_tokens": 9
  }
}
```

### 4.2. Array Input (Batch)

```bash
curl -X POST http://localhost:8080/v1/embeddings \
  -H "Authorization: Bearer sk-virtual-abc123" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "text-embedding-3-small",
    "input": [
      "First document to embed",
      "Second document to embed"
    ]
  }'
```

Response:

```json
{
  "object": "list",
  "data": [
    {
      "object": "embedding",
      "index": 0,
      "embedding": [0.012, -0.034, ...]
    },
    {
      "object": "embedding",
      "index": 1,
      "embedding": [-0.021, 0.045, ...]
    }
  ],
  "model": "text-embedding-3-small",
  "usage": {
    "prompt_tokens": 10,
    "total_tokens": 10
  }
}
```

## 5. Supported Providers & Models

### 5.1. OpenAI & OpenAI-Compatible Endpoints

Any provider that implements the OpenAI `/v1/embeddings` API works through HyperInfer's OpenAI-compatible provider. This includes:

- **OpenAI**: `text-embedding-3-small`, `text-embedding-3-large`, `text-embedding-ada-002`
- **Ollama**: Any embedding model exposed via Ollama's `/v1/embeddings` endpoint
- **llama-server / llama-swap**: Local embedding models
- **vLLM**: Embedding models served through vLLM
- **OpenRouter**: Embedding models available on OpenRouter
- **Custom OpenAI-compatible instances**: Any self-hosted or third-party endpoint

Configure these as deployments with `provider: "openai"` and the appropriate `base_url`.

### 5.2. Gemini

Gemini embedding models are supported through the Gemini provider using the `:embedContent` (single input) and `:batchEmbedContents` (multiple inputs) endpoints.

- The `dimensions` request field maps to Gemini's `outputDimensionality` parameter.
- Model names are normalized automatically (the `models/` prefix is added if missing).
- Gemini batches are chunked into groups of 100 requests internally.

## 6. Notes & Caveats

- **Gemini usage estimation**: Gemini does not report token usage for embeddings. HyperInfer estimates token counts as `characters ÷ 4` for quota enforcement and cost accounting.
- **Base64 encoding**: When `encoding_format: "base64"` is requested, the gateway encodes the response vectors. Upstream providers are always queried for float values, so there is a single encoding boundary.
- **Chat-only plugins**: Plugins that operate on `ChatRequest` (such as the redaction pre-request plugin) do not run on embedding requests.
- **Non-streaming**: Embeddings are always returned as complete responses; there is no streaming variant.
- **Vector count validation**: If a provider returns a different number of vectors than inputs, the response is rejected as an error rather than silently dropping inputs.

## 7. Using from the Rust Client

The `HyperInferClient` exposes an `embed` method that mirrors the chat flow (routing, telemetry, error handling):

```rust
use hyperinfer_client::HyperInferClient;
use hyperinfer_core::embeddings::{EmbeddingInput, EmbeddingRequest};

let client = HyperInferClient::new_local(config).await?; // config: hyperinfer_core::Config
let request = EmbeddingRequest {
    model: "text-embedding-3-small".to_string(),
    input: EmbeddingInput::Single("Hello, world!".to_string()),
    dimensions: None,
    encoding_format: None,
    user: None,
};

let response = client.embed("sk-virtual-abc123", request).await?;
println!("Embedding dimension: {}", response.data[0].embedding.len());
```
