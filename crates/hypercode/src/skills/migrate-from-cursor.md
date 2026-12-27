---
name: migrate-from-cursor
description: Migrate .cursorrules, .cursor/rules/*.mdc, and .cursor/mcp.json from Cursor to HyperCode
---

# Migrate from Cursor

This skill converts a Cursor configuration into HyperCode conventions.

## 1. Legacy rules (.cursorrules)

`.cursorrules` is a single plain-markdown rules file:

```
mkdir -p .hypercode
cp .cursorrules .hypercode/instructions.md
```

If the file mixes always-on rules with task-specific guidance, split it:
keep the always-on part in `.hypercode/instructions.md` and move
task-specific sections into `.hypercode/skills/<topic>.md` files (with
`name:`/`description:` frontmatter) so they load on demand instead of
every session.

## 2. Rule files (.cursor/rules/*.mdc)

`.mdc` files are markdown with a frontmatter block that Cursor reads
(`description`, `globs`, `alwaysApply`). For each file:

1. Strip the Cursor-specific keys (`globs`, `alwaysApply`).
2. Save the body as `.hypercode/skills/<name>.md` with HyperCode
   frontmatter:

```yaml
---
name: <rule-name>
description: <the original description>
---
```

3. Rules with `alwaysApply: true` belong in
   `.hypercode/instructions.md` instead (append, don't duplicate).
4. If the rule was glob-scoped (e.g. only for `*.ts`), note the scope
   in the description so the agent knows when to load it, e.g.
   `description: TypeScript conventions — load when editing .ts files`.

Verify with `/skills`.

## 3. MCP servers (.cursor/mcp.json)

Cursor uses `{"mcpServers": { "<name>": { ... } }}`, whereas HyperCode
uses `{"catalog_mode": true, "servers": [...]}` with explicit
`transport.type` (`stdio`, `streamable_http`, `sse`, or `gateway`) and
`"auto_load": true` for non-blocking parallel startup:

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

- User-scope servers (and any servers with API keys/tokens) go in
  `~/.hypercode/mcp.json`; project entries in `.hypercode/mcp.json`
  override same-named user entries.
- Load `$add-mcp` for full HTTP/SSE examples, then verify with
  `/mcp reload` and `/mcp`.

## 4. Wrap-up

1. `/docs` — confirm instructions are loaded.
2. `/skills` — confirm migrated rules are listed as `[project]`.
3. `/mcp` — confirm servers connect.
4. Remove `.cursorrules` and `.cursor/` once everything is verified.
5. Optional: encode your test/lint expectations in
   `.hypercode/gates.toml` so they are enforced, not just suggested.
