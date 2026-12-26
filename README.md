<div align="center">

  <img src="docs/assets/hyperinfer-icon.svg" width="110" alt="HyperInfer">

  # HyperInfer & HyperCode

  **Two complementary, open-source Rust tools for AI engineering — use either standalone, or together.**

  [![Docs](https://img.shields.io/badge/docs-docs.hyperinfer.dev-6d28d9?style=flat-square)](https://docs.hyperinfer.dev)
  [![GitHub Stars](https://img.shields.io/github/stars/AndroZa0812/HyperInfer?style=flat-square&logo=github)](https://github.com/AndroZa0812/HyperInfer)
  [![Crates.io](https://img.shields.io/crates/v/hyperinfer-core?style=flat-square&logo=rust)](https://crates.io/crates/hyperinfer-core)
  [![PyPI](https://img.shields.io/pypi/v/hyperinfer?style=flat-square&logo=pypi)](https://pypi.org/project/hyperinfer/)
  [![CI](https://img.shields.io/github/actions/workflow/status/AndroZa0812/HyperInfer/rust-ci.yml?style=flat-square&logo=githubactions)](https://github.com/AndroZa0812/HyperInfer/actions)
  [![License](https://img.shields.io/github/license/AndroZa0812/HyperInfer?style=flat-square)](LICENSE)

</div>

This monorepo houses two related products that share a Rust core:

| Product | What it is | Best for | Standalone? | Docs |
|---|---|---|---|---|
| **[HyperCode](crates/hypercode/README.md)** | Provider-agnostic AI coding agent (TUI, embedded WebUI, ACP/A2A server) | Developers running coding agents against any cloud or local model | **Yes** — talks directly to OpenAI, Anthropic, Gemini, Ollama, llama.cpp, vLLM, or any OpenAI-compatible API | [HyperCode README](crates/hypercode/README.md) |
| **HyperInfer** | High-performance LLM gateway & SDK (Rust + Python data plane + Axum control plane + Dashboard) | Platform & ML teams needing routing, virtual keys, budgets, embeddings, MCP hosting, and observability | **Yes** — deploy as an OpenAI-compatible gateway or embed the Rust/Python client directly | [docs.hyperinfer.dev](https://docs.hyperinfer.dev) |

## How They Fit Together

```text
  Standalone mode (zero infrastructure)
  ┌─────────────────────┐        ┌──────────────────────────────────────────┐
  │     HyperCode       │───────▶│  OpenAI / Anthropic / Gemini / Ollama /  │
  │  TUI · WebUI · ACP  │        │  llama.cpp / vLLM / OpenRouter / Custom  │
  └─────────────────────┘        └──────────────────────────────────────────┘

  Team / Gateway mode (optional)
  ┌─────────────────────┐        ┌──────────────────────────────────────────┐
  │     HyperCode       │───────▶│        HyperInfer Gateway (Axum)         │
  │  (or Rust / Python  │        │  Auth · Routing · Budgets · Embeddings   │
  │   SDK / OpenAI app) │        │  MCP Hosting · Shared Memory · Dashboard │
  └─────────────────────┘        └────────────────────┬─────────────────────┘
                                                      │
                                                      ▼
                                 ┌──────────────────────────────────────────┐
                                 │  Upstream LLM & Embedding Providers      │
                                 └──────────────────────────────────────────┘
```

- **Start with HyperCode** if you want a fast, single-binary coding agent with TUI, WebUI, MCP, skills, YAML recipes, parallel subagents, and persistent memory.
- **Start with HyperInfer** if you want a multi-provider LLM gateway, Rust/Python SDK, routing engine, virtual-key budgets, and admin dashboard.
- **Connect them** (`hypercode login --gateway <url> --key <vk_...>`) when you want team-wide model routing, spend limits, observability, and shared repo/team memories.

---

## Quick Start: HyperCode (Coding Agent)

Install the prebuilt binary (includes the embedded WebUI; verifies SHA-256):

```bash
# Linux / macOS
curl -fsSL https://raw.githubusercontent.com/AndroZa0812/HyperInfer/main/scripts/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/AndroZa0812/HyperInfer/main/scripts/install.ps1 | iex
```

Or via `cargo-binstall`:

```bash
cargo binstall hypercode
```

Connect a provider (cloud or local) and launch:

```bash
# Examples: openai, anthropic, gemini, ollama, llamacpp, vllm, opencode-go, openai-compatible
hypercode providers add llamacpp        # or: hypercode providers add openai --key sk-...
hypercode                               # interactive TUI
```

Other modes:
- `hypercode --web` — local WebUI (embedded SvelteKit app)
- `hypercode --acp` — Agent Client Protocol (ACP) JSON-RPC server over stdio
- `hypercode run --recipe <file.yaml>` — portable headless YAML recipes
- `hypercode update` — self-update to the latest GitHub release

See **[crates/hypercode/README.md](crates/hypercode/README.md)** for full HyperCode documentation (providers, tools, MCP, skills, persistent memory, subagents, and ACP/A2A).

---

## Quick Start: HyperInfer (LLM Gateway & SDK)

### 1. Gateway Server (Docker Compose)

```bash
git clone https://github.com/AndroZa0812/HyperInfer.git
cd HyperInfer
cp .env.example .env
# Set ADMIN_TOKEN and MCP_JWT_SECRET in .env (e.g. openssl rand -hex 32)
docker compose up -d
# Gateway & Dashboard: http://localhost:3000
# Health check:        http://localhost:3000/healthz
```

### 2. Kubernetes (Helm Chart)

A ready-to-use Helm chart lives in [`charts/hyperinfer`](charts/hyperinfer):

```bash
helm install hyperinfer ./charts/hyperinfer \
  --namespace hyperinfer --create-namespace \
  --set secrets.adminToken="$(openssl rand -hex 32)" \
  --set secrets.mcpJwtSecret="$(openssl rand -hex 32)"
```

See [docs/deployment/kubernetes.md](docs/deployment/kubernetes.md) for production values (external Postgres/Redis, Ingress, TLS, HPA, and Podman K8s testing).

### 3. Rust SDK (`hyperinfer-client`)

```bash
cargo add hyperinfer-client hyperinfer-core
```

```rust
use std::collections::HashMap;
use hyperinfer_client::HyperInferClient;
use hyperinfer_core::types::{ChatMessage, ChatRequest, Config};

let config = Config {
    api_keys: HashMap::from([("openai".to_string(), "sk-...".to_string())]),
    ..Default::default()
};
let client = HyperInferClient::new_local(config).await?;
let request = ChatRequest {
    model: "gpt-4o-mini".to_string(),
    messages: vec![ChatMessage::user("Hello!")],
    ..Default::default()
};
let response = client.chat("default", request).await?;
println!("{}", response.choices[0].message.content);
```

### 4. Python SDK (`hyperinfer`)

```bash
pip install hyperinfer
```

```python
import asyncio
from hyperinfer import Client

async def main():
    async with Client(api_keys={"openai": "sk-..."}) as client:
        response = await client.chat(
            model="gpt-4o-mini",
            messages=[{"role": "user", "content": "Hello!"}],
        )
        print(response["choices"][0]["message"]["content"])

asyncio.run(main())
```

---

## Key Capabilities

### HyperCode
- **Multi-surface:** Rich terminal TUI, embedded WebUI, headless `-p` / YAML recipes, plus ACP (`--acp`) and A2A (`--a2a-port` / `--a2a-stdio`) server modes.
- **Provider-agnostic:** Works with OpenAI, Anthropic, Gemini, Ollama, llama.cpp, vLLM, LM Studio, OpenCode Go/Zen, Nous Portal, NVIDIA NIM, or any OpenAI-compatible server.
- **Agent primitives:** File/search/bash tools with configurable approval modes, isolated git worktrees, parallel subagents, LSP diagnostics loop, MCP client, skills, lifecycle hooks, and 3-tier persistent memory.

### HyperInfer
- **Zero-latency data plane + centralized control plane:** Direct LLM calls with local routing, GCRA rate limiting (Redis), response caching, and config sync.
- **OpenAI-compatible proxy:** `POST /v1/chat/completions` (streaming & tool calling) and `POST /v1/embeddings` (with truncation and provider options).
- **Intelligent routing:** Weighted shuffle, latency-based, least-busy, usage-based, and cost-based strategies with fallbacks and cooldowns.
- **Governance & observability:** Virtual keys, per-team/key budgets, optional PII redaction, MCP gateway hosting, shared team/repo memories, OpenTelemetry + Langfuse tracing, and SvelteKit admin dashboard.
- **Rust & Python:** Native Rust crates plus PyO3 Python bindings, LangChain, and LlamaIndex integrations.

---

## Project Structure

```text
HyperInfer/
├── crates/
│   ├── hypercode/            # AI coding agent harness (TUI, WebUI host, ACP/A2A, MCP, memory)
│   ├── hyperinfer-core/      # Shared types (chat, embeddings, config), traits, errors
│   ├── hyperinfer-providers/ # Provider adapters (OpenAI, Anthropic, Gemini, OpenAI-compat)
│   ├── hyperinfer-router/    # Routing strategies, deployments, cooldowns, fallbacks
│   ├── hyperinfer-client/    # Thick data-plane client library (chat, embed, cache, OTel)
│   ├── hyperinfer-server/    # Axum control-plane gateway, proxy, auth, MCP, memories
│   └── hyperinfer-python/    # PyO3 Python bindings
├── apps/
│   ├── hypercode-web/        # SvelteKit WebUI embedded in HyperCode
│   └── dashboard/            # SvelteKit admin UI embedded in hyperinfer-server
├── packages/
│   └── ui/                   # Shared Svelte UI components
├── bindings/
│   ├── hyperinfer-langchain/ # LangChain integration
│   └── hyperinfer-llamaindex/# LlamaIndex integration
├── charts/
│   └── hyperinfer/           # Kubernetes Helm chart for hyperinfer-server
└── docs/                     # Documentation site (Zensical)
```

---

## Documentation

| Resource | Link |
|---|---|
| HyperCode Guide | [crates/hypercode/README.md](crates/hypercode/README.md) |
| Documentation Site | [docs.hyperinfer.dev](https://docs.hyperinfer.dev) |
| Kubernetes / Helm Deployment | [docs/deployment/kubernetes.md](docs/deployment/kubernetes.md) |
| Docker Deployment | [docs/deployment/docker.md](docs/deployment/docker.md) |
| Rust API Reference | [docs.rs/hyperinfer-core](https://docs.rs/hyperinfer-core) |
| Python Package | [pypi.org/project/hyperinfer](https://pypi.org/project/hyperinfer) |

## Contributing

Contributions are welcome! See [docs/contributing.md](docs/contributing.md) for local setup, linting, and testing guidelines.

## License

[GNU Affero General Public License v3.0 (AGPL-3.0)](LICENSE)
