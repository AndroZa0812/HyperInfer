# HyperCode

**A fast, provider-agnostic AI coding agent written in Rust.**

HyperCode is a single-binary coding agent harness built on [HyperInfer](../../README.md). It works **completely standalone** against cloud APIs or local inference servers (Ollama, llama.cpp, vLLM, LM Studio), and can optionally connect to a **HyperInfer Gateway** for team routing, budgets, observability, and shared memories.

---

## Install

**Linux / macOS** (detects OS/arch, verifies SHA-256, installs to `~/.hypercode/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/AndroZa0812/HyperInfer/main/scripts/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/AndroZa0812/HyperInfer/main/scripts/install.ps1 | iex
```

**Cargo (prebuilt binary via `cargo-binstall`):**

```bash
cargo binstall hypercode
```

**From source (with embedded WebUI):**

```bash
(cd apps/hypercode-web && bun install --frozen-lockfile && bun run build)
cargo build --release -p hypercode --features embedded-web
```

Keep prebuilt installs up to date with `hypercode update`.

---

## Quick Start

1. **Add a provider** (cloud or local):

```bash
# Local inference (no API key needed)
hypercode providers add llamacpp
hypercode providers use llamacpp

# Or cloud providers
hypercode providers add openai --key sk-...
hypercode providers add anthropic --key sk-ant-...
hypercode providers add gemini --key AIza...

# Or any OpenAI-compatible endpoint
hypercode providers add openai-compatible --url https://openrouter.ai/api/v1 --key sk-or-...
```

2. **Check discovered models and launch:**

```bash
hypercode models
hypercode                              # interactive TUI
hypercode -m gpt-4o "Fix failing tests"
```

3. **Connect to a HyperInfer Gateway (optional, for teams):**

```bash
hypercode login --gateway https://gateway.example.com --key vk_...
```

---

## Run Modes

| Mode | Command | Description |
|---|---|---|
| **Interactive TUI** | `hypercode` | Terminal UI with streaming output, slash commands, model picker, and approval prompts |
| **Single-shot CLI** | `hypercode -p "<prompt>"` | Run one task headlessly and exit (great for scripts/CI) |
| **YAML Recipes** | `hypercode run --recipe <file.yaml> [--param K=V]` | Portable, parameterized workflows with optional MCP servers |
| **Embedded WebUI** | `hypercode --web` | Local browser UI served directly from the binary |
| **ACP Server** | `hypercode --acp` | Agent Client Protocol (JSON-RPC 2.0 over stdio) for ACP-compatible editors/hosts |
| **A2A Server** | `hypercode --a2a-port 4099` / `--a2a-stdio` | Agent-to-Agent HTTP/SSE or stdio JSON-RPC server |

---

## Key Features

- **Workspace-aware tools:** `read_file`, `write_file`, `edit_file`, `list_files`, `grep`, `glob`, and `bash` with configurable approval modes (`smart`, `mutations`, `all`, `auto`, `chat`).
- **Context & token optimization:** Automatic history compaction (`/compact`), tool output pruning, prompt-prefix caching, and token usage tracking (`/tokens`).
- **Isolated git worktrees & parallel subagents:** Run tasks in isolated worktrees (`--worktree`) and delegate research/implementation to concurrent subagents.
- **MCP client:** Configure stdio or Streamable HTTP MCP servers in `~/.hypercode/mcp.json` or `.hypercode/mcp.json` (catalog mode keeps prompt prefixes stable).
- **Skills, hooks & instructions:** Discovers `AGENTS.md`, `CLAUDE.md`, `.hypercode.md`, skills (`/skills`), and lifecycle hooks (`/hooks`).
- **Persistent memory:** Tier 0 pinned Markdown (`~/.hypercode/USER.md`, `.hypercode/MEMORY.md`) plus local SQLite FTS5/vector memory (with optional HyperInfer server federation).
- **Session persistence:** Resume previous sessions with `hypercode --resume [id]`.

---

## Configuration

Inspect paths and settings anytime:

```bash
hypercode config path
hypercode config list
hypercode config set default_model <model>
hypercode config set approval_mode smart
```

- **Settings:** `~/.config/hypercode/config.toml`
- **Credentials (`0600`):** `~/.config/hypercode/credentials.toml`
- **User MCP config:** `~/.hypercode/mcp.json`
- **Pinned memory:** `~/.hypercode/USER.md` and `<workspace>/.hypercode/MEMORY.md`

---

## License

[GNU Affero General Public License v3.0 (AGPL-3.0)](../../LICENSE)
