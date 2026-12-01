# Local & Self-Hosted Providers

HyperInfer supports connecting to local and self-hosted LLM inference servers. This guide covers supported providers, security considerations, automatic model discovery, and tokenization delegation.

## Supported Provider Presets

HyperInfer includes built-in presets for popular local inference backends:

| Provider | Default URL | API Style |
|----------|-------------|-----------|
| Ollama | `http://localhost:11434` | Ollama native (`/api/chat`, `/api/tags`) |
| llama.cpp | `http://localhost:8080/v1` | OpenAI-compatible |
| vLLM | `http://localhost:8000/v1` | OpenAI-compatible |
| LM Studio | `http://localhost:1234/v1` | OpenAI-compatible |
| OpenAI-Compatible | Custom | OpenAI-compatible |

To add a local provider, navigate to **Providers** in the dashboard and select the appropriate preset, or use the API:

```bash
curl -X POST http://localhost:8080/v1/admin/providers \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "name": "local-ollama",
    "type": "ollama",
    "base_url": "http://localhost:11434",
    "enabled": true
  }'
```

## Enabling Localhost Upstreams

By default, HyperInfer blocks requests to localhost and private IP ranges to prevent SSRF attacks. To connect to local providers, set:

```bash
export ALLOW_LOCALHOST_UPSTREAMS=true
```

### Security Implications

When `ALLOW_LOCALHOST_UPSTREAMS=true`:

- **Allowed**: `127.0.0.0/8`, `::1`, and explicitly configured upstream URLs
- **Still blocked**: Link-local (`169.254.0.0/16`), cloud metadata (`169.254.169.254`), and other private ranges unless explicitly configured

> **Warning**: Do not enable `ALLOW_LOCALHOST_UPSTREAMS` in untrusted multi-tenant deployments where users can specify arbitrary upstream URLs. This setting is intended for single-tenant or trusted internal deployments.

## Automatic Model Discovery

HyperInfer can automatically discover models available on local providers, eliminating manual catalog entry.

### Via Dashboard

1. Navigate to **Models & Access**
2. Click **Discover Local / Provider Models**
3. Select the provider(s) to scan
4. Review discovered models and click **Add Selected** or **Add All**

### Via API

List available providers:

```bash
curl http://localhost:8080/v1/admin/providers \
  -H "Authorization: Bearer $TOKEN"
```

Trigger discovery:

```bash
curl -X POST http://localhost:8080/v1/admin/catalog/discover \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"provider_id": "local-ollama"}'
```

### Discovery Mechanisms

- **Ollama**: Queries `/api/tags` for available models, then `/api/show` for each model to retrieve details (parameter count, quantization, family)
- **OpenAI-compatible** (vLLM, llama.cpp, LM Studio): Queries `/v1/models` endpoint

Discovered models are merged into the catalog with:

- `source: "discovered:<provider>"` (e.g., `source: "discovered:ollama"`)
- `is_local: true`
- Zero-cost defaults (no per-token pricing)
- Provider-specific metadata (parameter count, context window)

## Tokenization Delegation

For accurate token counting, HyperInfer can delegate tokenization to the provider itself rather than using local approximations.

### Supported Providers

- **vLLM**: `POST /tokenize` endpoint
- **llama.cpp**: `POST /tokenize` endpoint (when enabled)

### Automatic Detection

During model discovery, HyperInfer automatically detects whether the provider supports tokenization and marks discovered models accordingly:

- `tokenizer_supported: true`
- `tokenizer_source: "provider"`

### Fallback Chain

When tokenizing, HyperInfer uses the following fallback chain:

1. **Provider tokenization** (if supported and detected)
2. **OpenAI tokenizer** (for OpenAI model families)
3. **Naive estimation** (character-based approximation)

### Configuration

Tokenization delegation is opt-in per deployment. To enable it for specific models:

```bash
curl -X PATCH http://localhost:8080/v1/admin/models/my-model \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "metadata": {
      "tokenizer": "provider"
    }
  }'
```

### Performance Considerations

- Provider tokenization uses a short timeout (typically 2 seconds) to avoid blocking requests
- Results are cached per model to minimize repeated calls
- UI and logs indicate when provider tokenization is used vs. fallback methods


