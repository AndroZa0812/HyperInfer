---
name: migrate-from-agy-codex
description: Migrate Antigravity (~/.gemini/config/skills/, ~/.agents/skills/, MCPs), Codex (AGENTS.md, .codex/), and Windsurf/OpenCode configs to HyperCode
---

# Migrate from Antigravity, Codex, and Windsurf/OpenCode

This skill consolidates agent configs from several tools into HyperCode
conventions. Apply only the sections for the tool you are leaving.

## 1. Antigravity (agy)

- **Skills** — Antigravity stores skills as `<name>/SKILL.md`
  directories in `~/.gemini/config/skills/` and `~/.agents/skills/`.
  HyperCode supports **both** `<name>/SKILL.md` directories and flat
  `<name>.md` files natively:
  - User-level (all projects): create the directory first with
    `mkdir -p ~/.hypercode/skills/`, then copy skill folders (or `.md`
    files) into it (e.g.
    `cp -r ~/.gemini/config/skills/code-review ~/.hypercode/skills/`).
  - Project-level: copy to `.hypercode/skills/` in the repository.
- **MCPs** — Antigravity stores MCP server configs in
  `~/.gemini/antigravity/mcp_config.json` (`{"mcpServers": {...}}`).
  HyperCode uses `{"catalog_mode": true, "servers": [...]}` in
  `~/.hypercode/mcp.json` (user, recommended for servers with tokens)
  or `.hypercode/mcp.json` (project). Convert each server entry into a
  `servers` array item (supporting `stdio`, `streamable_http`, `sse`,
  and `gateway` transports with `"auto_load": true` for non-blocking
  parallel startup) — load `$add-mcp` for the full schema and examples.
- Verify with `/skills` and `/mcp reload` followed by `/mcp`.

## 2. Codex

- **AGENTS.md** — HyperCode reads `AGENTS.md` at the repo root directly,
  so no move is needed. To consolidate into one canonical location
  instead: copy it to `.hypercode/instructions.md` and **delete the root
  `AGENTS.md`** — HyperCode loads every instruction file it finds
  (`AGENTS.md`, `HYPERCODE.md`, `CLAUDE.md`,
  `.hypercode/instructions.md`), so keeping both copies would embed the
  content twice in every prompt.
- **.codex/ config** — prompts (`prompts/*.md`) become skills: save
  each as `.hypercode/skills/<name>.md` with frontmatter and load via
  `/skills <name>`. Multistep automation fits
  `.hypercode/workflows/<name>.toml` with `[[params]]`.
- Verify with `/docs` and `/skills`.

## 3. Windsurf

- **.windsurfrules** — same treatment as `.cursorrules`: copy to
  `.hypercode/instructions.md`; split task-specific parts into skills.
- **.windsurf/workflows/** — each stepwise prompt becomes a
  `.hypercode/skills/<name>.md` (or a parameterized
  `.hypercode/workflows/<name>.toml` if it takes inputs).
- **MCP servers** from Windsurf settings → convert to HyperCode's
  `{"catalog_mode": true, "servers": [...]}` format in
  `~/.hypercode/mcp.json` or `.hypercode/mcp.json` (see `$add-mcp`).

## 4. OpenCode

- **AGENTS.md / opencode.json** — `AGENTS.md` is read as-is. Plugin or
  agent definitions map to `.hypercode/agents/<name>.md` profiles:

```yaml
---
name: reviewer
description: Code review specialist
model: <model-id>
allowed_tools:
  - read_file
  - grep
---
<agent system prompt>
```

- Custom commands/skills → `.hypercode/skills/*.md` (or `<name>/SKILL.md`).
- MCP servers from `opencode.json` → convert to HyperCode's
  `{"catalog_mode": true, "servers": [...]}` format in
  `~/.hypercode/mcp.json` or `.hypercode/mcp.json` (see `$add-mcp`).

## 5. Wrap-up (all tools)

1. `/skills` — everything migrated appears, tagged `[project]` or
   `[user]`.
2. `/mcp reload` then `/mcp` — servers connect in parallel and tools list.
3. `/docs` — instructions are loaded into the system prompt.
4. Remove the old config directories only after verifying each list.
5. Deduplicate: if several tools defined near-identical rules, keep one
   canonical skill and delete the rest.
