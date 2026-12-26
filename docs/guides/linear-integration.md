# Linear Integration

Connect HyperCode to Linear using Linear's official remote MCP server: a
centrally hosted Streamable HTTP endpoint at `https://mcp.linear.app/mcp`. It
uses OAuth 2.1, or a Linear API key sent as a bearer token.

There is no `npx` package to install and no local process to spawn.

## Prerequisites

- A Linear API key with read/write scopes (generate at
  https://linear.app/settings/api). HyperCode sends it as
  `Authorization: Bearer $LINEAR_API_KEY`.
- No team ID is needed: the server exposes the workspaces your credential can
  access. For read-only access use `https://mcp.linear.app/mcp/readonly`, or
  request the `read` scope.

## Configuration

Add the Linear MCP server to your `.hypercode/mcp.json`:

```json
{
  "servers": [
    {
      "name": "linear",
      "transport": {
        "type": "streamable_http",
        "url": "https://mcp.linear.app/mcp",
        "headers": {
          "Authorization": "Bearer $LINEAR_API_KEY"
        }
      },
      "enabled": true,
      "auto_load": true
    }
  ]
}
```

Values starting with `$` are resolved from the environment at connect time, so
the key stays out of the config file.

```bash
export LINEAR_API_KEY="your-api-key-here"
```

If you prefer OAuth, point a client that supports remote MCP sign-in at the same
URL; the endpoint is identical. HyperCode's current setup uses the bearer key.

Removing an older stdio setup: delete any server entry that runs
`npx -y @modelcontextprotocol/server-linear` and replace it with the HTTP entry
above. That package is not Linear's official server.

## Available tools

Tools are namespaced as `linear__<tool>`. The exact list depends on the server
version, so ask the server rather than trusting a list:

```
/mcp tools linear
```

`/mcp status linear` shows the connection state and tool count.

## Example: Create Issue from Code Review

```yaml
# .hypercode/recipes/create-linear-issue.yaml
title: Create Linear Issue
description: Create a Linear issue from code review findings
instructions: |
  Create a Linear issue for the following bug:
  Title: {{title}}
  Description: {{description}}
  Priority: {{priority}}
parameters:
  - name: title
    type: string
    required: true
  - name: description
    type: string
    required: true
  - name: priority
    type: enum
    values: [urgent, high, medium, low]
    default: medium
mcp_servers:
  - linear
```

Run it:

```bash
hypercode run --recipe create-linear-issue \
  --param title="Fix null pointer in auth module" \
  --param description="User reported crash when token expires" \
  --param priority=high
```

## Example: List Open Issues

```yaml
# .hypercode/recipes/list-linear-issues.yaml
title: List Open Linear Issues
description: List all open issues in the workspace
instructions: |
  List all open issues in our Linear workspace.
  Group them by priority and summarize the top 5 most urgent.
mcp_servers:
  - linear
```

## Troubleshooting

- **Authentication errors**: check `LINEAR_API_KEY` is exported, is a current
  key, and has the scopes you need. `/mcp status linear` shows the connect
  error.
- **404 or connection refused**: the URL must be `https://mcp.linear.app/mcp`.
  The legacy `/sse` endpoint is retired and HyperCode does not implement SSE.
- **Tool not found**: run `/mcp tools linear`; tool names come from the server,
  and older guides may list names this version does not expose.
- **Read-only behaviour**: use `https://mcp.linear.app/mcp/readonly` if you do
  not want write tools available.