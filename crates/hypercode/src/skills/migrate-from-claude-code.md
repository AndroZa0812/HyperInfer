---
name: migrate-from-claude-code
description: Migrate CLAUDE.md, .claude/skills/, .claude/commands/, .mcp.json, and hooks from Claude Code to HyperCode
---

# Migrate from Claude Code

This skill moves a Claude Code setup into HyperCode conventions. Run the
steps in order; each is independently verifiable.

## 1. Project instructions (CLAUDE.md)

`CLAUDE.md` → `.hypercode/instructions.md`:

```
mkdir -p .hypercode
cp CLAUDE.md .hypercode/instructions.md   # or merge into an existing file
rm CLAUDE.md
```

**Remove `CLAUDE.md` after copying.** HyperCode loads every instruction
file it finds (`CLAUDE.md`, `AGENTS.md`, `HYPERCODE.md`,
`.hypercode/instructions.md`), so keeping both copies embeds the content
twice in every prompt.

Keep `AGENTS.md`/`HYPERCODE.md` at the repo root only if other tooling
needs them — and then don't duplicate their content in
`.hypercode/instructions.md`. Verify: `/docs` and the session banner
show the instructions are loaded.

## 2. Skills (.claude/skills/)

Claude Code skills are markdown with frontmatter — either flat
`<name>.md` files or `<name>/SKILL.md` directories. HyperCode supports
both layouts directly:

```
mkdir -p .hypercode/skills
cp -r .claude/skills/* .hypercode/skills/
```

- Keep the `name:` and `description:` frontmatter fields as-is; if a
  file has no frontmatter, add it (the file stem or directory name is
  used as fallback).
- Body stays unchanged — it is plain markdown instructions.
- Verify with `/skills`: migrated skills appear as `[project]` entries.
- User-level skills (`~/.claude/skills/`) go to `~/.hypercode/skills/`
  to apply across all projects.

## 3. Commands (.claude/commands/)

Claude Code commands (`/<name>.md` files) have no direct 1:1 target:

- **Fixed-prompt commands** → skills: copy the body into
  `.hypercode/skills/<name>.md` with frontmatter, and load with
  `/skills <name>`.
- **Parameterized workflows** → `.hypercode/workflows/<name>.toml`
  with a `[[params]]` block and a `prompt = "… {{param}} …"` template;
  run with `/workflow <name> key=value`.

## 4. MCP servers (.mcp.json)

Claude Code uses `{"mcpServers": { "<name>": { ... } }}`, whereas
HyperCode uses a `servers` array in `{"catalog_mode": true, "servers": [...]}`
(supporting `stdio`, `streamable_http`, `sse`, and `gateway` transports
with `"auto_load": true` for parallel background startup):

```json
{
  "catalog_mode": true,
  "servers": [
    {
      "name": "example",
      "transport": { "type": "stdio", "command": "npx", "args": ["-y", "pkg"], "env": {} },
      "enabled": true,
      "auto_load": true
    }
  ]
}
```

- Put personal/authenticated servers (`~/.claude.json` `mcpServers`) in
  `~/.hypercode/mcp.json` (never commit secrets into `.hypercode/mcp.json`).
- Project-scoped servers go in `.hypercode/mcp.json` (overrides
  same-named user entries).
- Load `$add-mcp` for full `streamable_http`/`sse` examples, then run
  `/mcp reload` and `/mcp` to verify.

## 5. Hooks (settings.json hooks)

Claude Code hook JSON (`PreToolUse`, `PostToolUse`, …) maps to
`.hypercode/hooks/<name>.toml`:

```toml
event = "PostToolUse"
command = "cargo fmt"
matcher = "*.rs"        # optional file glob
```

Event names are case-insensitive in HyperCode. Inspect the result with
`/hooks`. User-wide hooks belong in `~/.hypercode/hooks.json`.

## 6. Wrap-up

1. Run `/skills`, `/mcp`, `/hooks` and confirm everything is listed.
2. Delete or archive the `.claude/` directory once verified.
3. Optional: add a `.hypercode/gates.toml` so verification
   (`cargo test`, linting) runs as a gate — Claude Code had no
   equivalent, so this is a good moment to add one.
