---
name: migrate-from-agy-codex
description: Migrate Antigravity (~/.gemini/config/skills/, ~/.agents/skills/, MCPs), Codex (AGENTS.md, .codex/), and Windsurf/OpenCode configs to HyperCode
---

# Migrate from Antigravity, Codex, and Windsurf/OpenCode

This skill consolidates agent configs from several tools into HyperCode
conventions. Apply only the sections for the tool you are leaving.

## 1. Antigravity (agy)

- **Skills** — Antigravity keeps skills in
  `~/.gemini/config/skills/` and `~/.agents/skills/` as markdown with
  frontmatter; HyperCode uses the same shape:
  - User-level (all projects): copy files to `~/.hypercode/skills/`.
  - Project-level: copy to `.hypercode/skills/` in the repository.
- **MCPs** — Antigravity stores server configs alongside its skill
  dirs; export them as `{"mcpServers": {...}}` JSON into
  `.hypercode/mcp.json` (project) or `~/.hypercode/mcp.json` (user).
- Verify with `/skills` and `/mcp`.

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
- **MCP servers** from Windsurf settings → `.hypercode/mcp.json`.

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

- Custom commands/skills → `.hypercode/skills/*.md`.
- MCP servers from `opencode.json` → `.hypercode/mcp.json`.

## 5. Wrap-up (all tools)

1. `/skills` — everything migrated appears, tagged `[project]` or
   `[user]`.
2. `/mcp` — servers connect and tools list.
3. `/docs` — instructions are loaded into the system prompt.
4. Remove the old config directories only after verifying each list.
5. Deduplicate: if several tools defined near-identical rules, keep one
   canonical skill and delete the rest.
