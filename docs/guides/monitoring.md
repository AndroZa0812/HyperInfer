# Monitoring & Observability Guide

HyperInfer is designed to be **observable by default**. Every LLM call is traced, every token is counted, and every error is recorded. This guide covers the telemetry stack, metrics, logging, and how to integrate with your existing observability infrastructure.

## 1. The Two Pillars of Observability

HyperInfer currently emits data via two mechanisms:

| Pillar | What You Get | Where It Goes |
| :--- | :--- | :--- |
| **Distributed Traces** | Per-request spans with model, tokens, and latency | OpenTelemetry collector (OTLP) |
| **Structured Logs** | JSON logs via the `tracing` crate | stdout / log aggregators |

!!! note "Metrics Endpoint"
    A Prometheus `/metrics` endpoint is a planned follow-up. Currently, metrics are derived from logs and traces rather than scraped directly.

---

## 2. OpenTelemetry Integration

HyperInfer uses **OpenTelemetry** with OTLP export. The GenAI semantic conventions are followed for span attributes.

### 2.1. Enabling Telemetry (Rust)

The actual signature is:

```rust
use hyperinfer_client::init_telemetry;

// Takes a single endpoint URL
init_telemetry("http://localhost:4318").expect("Failed to init telemetry");
```

For custom headers (e.g., authentication):

```rust
use hyperinfer_client::init_telemetry_with_headers;

init_telemetry_with_headers(
    "https://otel-collector.example.com/v1/traces",
    vec![("Authorization".to_string(), "Bearer my-token".to_string())]
).expect("Failed to init telemetry");
```

### 2.2. Langfuse Integration

```rust
use hyperinfer_client::init_langfuse_telemetry;

init_langfuse_telemetry(
    "lf-public-key",
    "lf-secret-key",
    Some("https://cloud.langfuse.com"),
).expect("Failed to init Langfuse");
```

!!! note "Langfuse v4 OTLP"
    `init_langfuse_telemetry` exports to `{host}/api/public/otel/v1/traces` with HTTP Basic Auth and the header `x-langfuse-ingestion-version: 4` for the Langfuse v4 OTLP observations pipeline. Trailing slashes on the host URL are normalized. Requires Langfuse Cloud or self-hosted Langfuse v4.

### 2.3. Server-Side Langfuse v4 OTLP Tracing

The HyperInfer server can export traces to Langfuse v4 via OTLP when the following environment variables are set:

| Variable | Description |
| :--- | :--- |
| `LANGFUSE_PUBLIC_KEY` | Langfuse public key (required) |
| `LANGFUSE_SECRET_KEY` | Langfuse secret key (required) |
| `LANGFUSE_HOST` | Langfuse host URL (default: `https://cloud.langfuse.com`) |

When both `LANGFUSE_PUBLIC_KEY` and `LANGFUSE_SECRET_KEY` are set, the server automatically initializes OTLP export to Langfuse. All proxy routes are traced:

- `/v1/chat/completions`
- `/v1/messages`
- `/v1/responses`
- `/v1beta/models/{model}:generateContent` / `:streamGenerateContent`

Each span includes GenAI semantic convention attributes, Langfuse observation context, and redacted input/output previews. The `RedactionPlugin` automatically scrubs PII and secrets from span attributes.

### 2.4. Generic OTLP Export (Python)

For any OTLP-compatible collector (Jaeger, Tempo, Grafana Cloud, etc.):

```python
from hyperinfer.telemetry import init_telemetry, shutdown_telemetry

# Point at your OTLP HTTP endpoint
init_telemetry("http://localhost:4318/v1/traces")

# ... make LLM calls ...

shutdown_telemetry()
```

With custom headers (e.g., for authentication):

```python
from hyperinfer.telemetry import init_telemetry_with_headers

# Dict form
init_telemetry_with_headers(
    "https://otel.example.com/v1/traces",
    {"Authorization": "Bearer my-token"}
)

# List-of-tuples form (also supported)
init_telemetry_with_headers(
    "https://otel.example.com/v1/traces",
    [("Authorization", "Bearer my-token")]
)
```

### 2.5. Local Jaeger with Docker Compose

HyperInfer includes an optional `observability` Docker Compose profile that spins up Jaeger:

```bash
# Start Jaeger alongside your stack
docker compose --profile observability up -d

# Jaeger UI: http://localhost:16686
# OTLP HTTP endpoint: http://localhost:4318/v1/traces
# OTLP gRPC endpoint: localhost:4317
```

Then configure your Python client:

```python
from hyperinfer.telemetry import init_telemetry, shutdown_telemetry

init_telemetry("http://localhost:4318/v1/traces")
# ... make calls, spans appear in Jaeger UI ...
shutdown_telemetry()
```

### 2.6. Langfuse Integration (Python)

```python
from hyperinfer.telemetry import init_langfuse_telemetry, shutdown_telemetry

init_langfuse_telemetry(
    public_key="pk-lf-...",
    secret_key="sk-lf-...",
    langfuse_host="https://cloud.langfuse.com"  # optional
)
# ... make calls, traces appear in Langfuse ...
shutdown_telemetry()
```

### 2.7. LangSmith Integration

**Option 1: Direct OTLP export from Python**

LangSmith accepts OTLP traces with API key headers:

```python
from hyperinfer.telemetry import init_telemetry_with_headers, shutdown_telemetry

init_telemetry_with_headers(
    "https://api.smith.langchain.com/otel/v1/traces",
    {
        "x-api-key": "ls-your-api-key",
        "Langsmith-Project": "your-project-name"
    }
)
# ... make calls, traces appear in LangSmith ...
shutdown_telemetry()
```

Note: `init_telemetry_with_headers` also accepts `list[tuple[str, str]]` for headers.

**Option 2: Using `hyperinfer-langchain` with LangSmith auto-tracing**

If you're using the LangChain integration, LangSmith tracing is built-in:

```bash
export LANGSMITH_TRACING=true
export LANGSMITH_API_KEY=ls-your-api-key
export LANGSMITH_PROJECT=your-project-name
```

```python
from hyperinfer_langchain import HyperInferChatModel

model = HyperInferChatModel(model="gpt-4o")
response = model.invoke("Hello!")
# Traces automatically sent to LangSmith
```

### 2.8. GenAI & Langfuse v4 Span Attributes

The client library automatically attaches GenAI-convention attributes to every LLM call span. For Langfuse v4, child spans are propagated via context to form observation trees.

| Attribute | Description |
| :--- | :--- |
| `gen_ai.provider.name` | Provider name (e.g., `openai`, `anthropic`) |
| `gen_ai.operation.name` | Operation type (e.g., `chat`, `completion`) |
| `gen_ai.request.model` | The requested model |
| `gen_ai.response.model` | The actual model that responded |
| `gen_ai.usage.input_tokens` | Prompt tokens |
| `gen_ai.usage.output_tokens` | Completion tokens |
| `gen_ai.response.id` | Response ID from the provider |
| `gen_ai.response.finish_reasons` | Finish reason(s) (e.g., `stop`, `length`) |
| `langfuse.observation.type` | Observation type (e.g., `generation`) |
| `langfuse.observation.input` | Redacted input preview |
| `langfuse.observation.output` | Redacted output preview |
| `user.id` | User identifier |
| `session.id` | Session identifier |
| `langfuse.metadata.team_id` | Team ID |
| `langfuse.metadata.api_key_id` | API key ID |
| `langfuse.metadata.deployment_id` | Deployment ID |
| `langfuse.metadata.cache_hit` | Whether the response was cached |
| `langfuse.metadata.is_fallback` | Whether a fallback model was used |

These are set via helper functions:

```rust
use hyperinfer_client::{set_gen_ai_attributes, set_gen_ai_usage, set_gen_ai_response};

let span = tracing::info_span!("chat");
set_gen_ai_attributes(&span, "openai", "gpt-4o", "chat");
set_gen_ai_usage(&span, 100, 50);
set_gen_ai_response(&span, "resp-abc123", "stop");
```

---

## 3. Usage Tracking via Redis Streams

Usage data is pushed to **Redis Streams** via `XADD` for durability and ordered delivery. This allows multiple consumers to process the data independently.

### 3.1. The `TelemetryConsumer`

The control plane includes a `TelemetryConsumer` (in `hyperinfer_core`) that reads usage records from Redis Streams consumer groups. It provides:

*   **Consumer groups** for horizontal scaling.
*   **Automatic acknowledgment** of successfully processed records.
*   **Retry logic** for failed processing.

```rust
use hyperinfer_core::TelemetryConsumer;

let consumer = TelemetryConsumer::new(redis_url, "billing-pipeline").await?;
consumer.run().await?;
```

---

## 4. Structured Logging

HyperInfer emits structured logs via the `tracing` crate.

### 4.1. Log Levels

| Level | When to Use |
| :--- | :--- |
| `ERROR` | Something failed and the request could not complete. |
| `WARN` | Something unexpected happened, but the request succeeded (e.g., a fallback was triggered). |
| `INFO` | Normal operational events (server started, deployment created). |
| `DEBUG` | Detailed diagnostic info (every LLM call, every routing decision). |
| `TRACE` | Extremely verbose (full request/response bodies). |

### 4.2. Enabling Logs

Set the `RUST_LOG` environment variable to control verbosity:

```bash
# Show all info-level logs from hyperinfer crates
export RUST_LOG=hyperinfer=info
cargo run --bin hyperinfer-server

# Debug-level for the router only
export RUST_LOG=hyperinfer_router=debug
cargo run --bin hyperinfer-server
```

### 4.3. Example Log Line

Logs are emitted in a structured format via `tracing_subscriber`:

```text
2026-06-06T12:34:56.789Z  INFO hyperinfer::router: Request routed successfully
    request_id=req_abc123 model=gpt-4o deployment=gpt-4o-prod provider=openai
    latency_ms=342 tokens=150
```

---

## 5. The `Client` Telemetry Lifecycle

The `hyperinfer-client` library starts its own background task on `init()` that:

1.  Connects to Redis.
2.  Subscribes to configuration changes via Redis Pub/Sub.
3.  Pushes usage records to a Redis Stream.
4.  Rebuilds the deployment pool when config changes.

```text
[INFO  hyperinfer_client] Telemetry stream started
[INFO  hyperinfer_client] Connected to Redis at redis://localhost:6379
[INFO  hyperinfer_client] Subscribed to config changes
[INFO  hyperinfer_client] Rebuilt deployment pool after config update
```

This task runs until `close()` is called.

---

## 6. Comparison Table: Observability Features

| Feature | Data Plane (Client) | Control Plane (Server) |
| :--- | :--- | :--- |
| **OpenTelemetry Traces** | Emits per-request spans | Opt-in Langfuse v4 OTLP via `LANGFUSE_*` env vars |
| **Structured Logs** | Yes (via `tracing`) | Yes (via `tracing`) |
| **Usage Tracking** | Pushes to Redis Streams | Consumes via `TelemetryConsumer` |
| **Health Endpoints** | N/A (client-side) | `/healthz` (liveness only) |
| **Prometheus Metrics** | Not yet | Not yet (planned) |
