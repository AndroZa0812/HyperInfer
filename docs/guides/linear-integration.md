# Linear Integration

Connect HyperCode to your Linear workspace using the official Linear MCP server.

## Prerequisites

- A Linear API key (generate at https://linear.app/settings/api)
- Your Linear team ID (found in your Linear workspace URL)

## Configuration

Add the Linear MCP server to your `.hypercode/mcp.json`:

```json
{
  "servers": [
    {
      "name": "linear",
      "transport": {
        "type": "stdio",
        "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-linear"],
        "env": {
          "LINEAR_API_KEY": "$LINEAR_API_KEY",
          "LINEAR_TEAM_ID": "$LINEAR_TEAM_ID"
        }
      },
      "enabled": true,
      "auto_load": true
    }
  ]
}
```

Set the environment variables:

```bash
export LINEAR_API_KEY="your-api-key-here"
export LINEAR_TEAM_ID="your-team-id-here"
```

## Available Tools

Once configured, the following Linear tools become available:

- `linear__list_issues` - List issues in your workspace
- `linear__get_issue` - Get details of a specific issue
- `linear__create_issue` - Create a new issue
- `linear__update_issue` - Update an existing issue
- `linear__list_teams` - List all teams
- `linear__list_projects` - List all projects
- `linear__search_issues` - Search issues by query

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

- **Authentication errors**: Verify your `LINEAR_API_KEY` is correct and has the right scopes
- **Team ID errors**: Ensure `LINEAR_TEAM_ID` matches your workspace
- **Tool not found**: Run `hypercode mcp list` to verify the server is connected
