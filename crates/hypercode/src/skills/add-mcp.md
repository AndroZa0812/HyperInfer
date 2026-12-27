---
name: add-mcp
description: Add, configure, and troubleshoot stdio and HTTP/SSE MCP servers in HyperCode (~/.hypercode/mcp.json and .hypercode/mcp.json)
---

# Add & Configure MCP Servers in HyperCode

Use this skill whenever adding, editing, or troubleshooting Model Context Protocol (MCP) servers in HyperCode.

## 1. Choose Config Scope & Inspect Existing Servers

HyperCode merges two JSON config files on startup and on `/mcp reload`:

1. **User-level (all projects, recommended for servers with personal API keys):**
   `~/.hypercode/mcp.json`
2. **Workspace-level (shared per repo, overrides same-named user entries):**
   `<workspace>/.hypercode/mcp.json`

Inspect what is already configured before editing:

- Run `/mcp` (or `/mcp list` / `/mcp inspect <server>`) to view active servers, transports, connection status, masked credentials, and tool counts.
- **Do not read raw `~/.hypercode/mcp.json` verbatim into assistant context** when it may contain live bearer tokens or API keys — inspect only redacted views (server names, transport types, flags) and preserve untouched entries when editing.

## 2. Exact `mcp.json` Schema

HyperCode uses a `servers` array (not `mcpServers`):

```json
{
  "catalog_mode": true,
  "servers": [
    {
      "name": "filesystem",
      "transport": {
        "type": "stdio",
        "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
        "env": {}
      },
      "enabled": true,
      "auto_load": false
    },
    {
      "name": "linear",
      "transport": {
        "type": "streamable_http",
        "url": "https://mcp.linear.app/mcp",
        "headers": {
          "Authorization": "Bearer <token>"
        }
      },
      "enabled": true,
      "auto_load": true
    }
  ]
}
```

### Supported Transport Types
- **`stdio`**: local subprocess (`command`, optional `args`, optional `env`).
- **`streamable_http`**: modern MCP HTTP endpoint (`url`, optional `headers`). Prefer this over `sse` for hosted MCP servers (e.g. Linear, GitHub, Context7).
- **`sse`**: legacy Server-Sent Events endpoint (`url`, optional `headers`).
- **`gateway`**: HyperInfer gateway MCP proxy (`url`, optional `headers`).

### Key Flags
- **`enabled`** (default `true`): disabled servers are skipped and disconnected on `/mcp reload`.
- **`auto_load`** (default `false`): when `true`, HyperCode connects in parallel in the background at startup without blocking the TUI or ACP handshake.
- **`catalog_mode`** (default `true`): defers full MCP tool JSON schemas until requested via `load_skill`, keeping prompt token usage small.

## 3. Safe Secret Handling

- **Never commit tokens or API keys** into a repository's `.hypercode/mcp.json`.
- Put personal credentials (`Authorization` headers, API keys in `env`) in **`~/.hypercode/mcp.json`**. On Unix, create it with `0600` permissions (or run `chmod 600 ~/.hypercode/mcp.json` before adding credentials) so a default `022` umask never leaves tokens world-readable; verify edits preserve `0600`.
- If a workspace `.hypercode/mcp.json` is committed to git, omit secret values or keep only unauthenticated/local server definitions there.

## 4. Reload & Verify Connectivity

After editing `mcp.json` (or using `/mcp add`):

1. Run **`/mcp reload`** — refetches both `~/.hypercode/mcp.json` and `.hypercode/mcp.json` from disk, disconnects removed/disabled servers, and reconnects `auto_load` servers in parallel.
2. Run **`/mcp`** (or `/mcp status`) — confirm the server shows `connected` and a non-zero tool count.
3. Run **`/mcp tools <server>`** (or `/mcp inspect <server>`) to list discovered tools.
4. If `auto_load` is `false`, connect on demand with **`/mcp load <server>`**.

## 5. Troubleshooting

- **`Invalid JSON response` on a remote HTTP server**: check whether the endpoint speaks `streamable_http` vs. `sse`, and verify the URL path (many hosted servers use `/mcp`, not `/sse`).
- **401 / 403 Unauthorized**: verify the `Authorization` header format (`Bearer <token>`) and check token expiration/scopes.
- **Timeout or spawn error on `stdio`**: verify the `command` binary (`npx`, `uvx`, `node`, etc.) is on `PATH` and works when invoked directly in a shell; check stderr output.
- **Slow startup**: ensure slow or flaky servers have `"auto_load": false` (load on demand via `/mcp load <server>`) or verify network reachability.
