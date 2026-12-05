---
name: hypercode-setup
description: Configure HyperCode providers, local LLMs and gateway, instructions, hooks, gates, worktrees, and the WebUI
---

# HyperCode Setup

This skill configures a HyperCode installation end to end: model
providers (cloud, gateway, or local LLMs), workspace instructions, hooks,
verification gates, worktrees, and the WebUI. Work through the sections
that apply; skip the rest.

## 1. Providers and models

- Pick a model for the session: `hypercode --model <model-id>`, or
  switch mid-session with `/model`. Check what is reachable:
  `hypercode models` (optionally `--provider <id>`, `--search <term>`).
- Editor/compaction model (used for titling and summarization):
  set `HYPERCODE_EDITOR_MODEL=<model-id>` or pass `--editor-model`.

### Gateway (shared API access)

If your team runs a HyperInfer gateway:

```
hypercode login --gateway https://gateway.example.com --key <api-key>
```

Credentials are stored via `hypercode config` (see below). Verify with
`hypercode models` — gateway models appear alongside direct providers.

### Local LLMs (Ollama, LM Studio, vLLM, llama.cpp)

1. Start your local server (e.g. `ollama serve`).
2. Point HyperCode at it: `HYPERCODE_LOCAL_URL=http://127.0.0.1:11434`
   (or `hypercode config set local_url http://127.0.0.1:11434`).
3. `hypercode models` should now list local models; select one with
   `--model` or `/model`.

## 2. Workspace instructions

- Interactive bootstrap: run `/init` inside the REPL to scaffold a
  `.hypercode/` directory for the current repository.
- Always-on rules live in `.hypercode/instructions.md`; HyperCode also
  honors a top-level `HYPERCODE.md` or `AGENTS.md`. Keep rules short and
  imperative; every session pays the token cost of this file.
- Inspect what is loaded: `/config` and `/docs`.

## 3. Hooks and gates

- Hooks run shell commands on lifecycle events. Project hooks:
  `.hypercode/hooks/<name>.toml` with `event`, `command`, optional
  `matcher` glob; user-wide hooks: `~/.hypercode/hooks.json`. Inspect
  with `/hooks`.
- Verification gates run before a change is considered done
  (`.hypercode/gates.toml`):

```toml
[[gates]]
name = "fmt"
command = "cargo fmt --all -- --check"
timeout_secs = 60

[[gates]]
name = "tests"
command = "cargo test --lib"
timeout_secs = 300
```

## 4. Worktrees

Isolate risky work: start a session with `hypercode --worktree <name>`,
or manage existing ones with `/worktree [status|diff|cleanup]`. Changes
land on a scratch branch; review with `/worktree diff` before merging
back.

## 5. WebUI

- `hypercode web` (alias `serve`) starts the web UI on port 3200;
  customize with `--web-port`. Secure it with `--web-token <token>`
  (or `HYPERCODE_WEB_TOKEN`) and open the browser automatically unless
  `--web-no-open` is passed.
- If the binary was built without `embedded-web`, the UI route returns
  a build hint; install a release binary (see `hypercode update`) or
  build with `--features embedded-web`.

## 6. Verify the setup

1. `hypercode models` lists the intended provider(s).
2. `/tokens` (alias `/status`) shows the active model and usage.
3. `/docs` prints the bundled conventions reference.
4. `/skills` lists built-in and project skills.
